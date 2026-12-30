//! Synced entity rows (workspace doc) and local projections.
//!
//! In zeron these were synced Postgres rows; in zeron they live in the per-org
//! workspace Loro doc (see docs/architecture.md §2.2) with the same field surface.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{HarnessId, ReasoningLevel, SandboxLevel, SubagentRun, SubagentRunMode};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub last_seen_at: Option<DateTime<Utc>>,
    /// First registration time (zeron devices.created_at — the Devices page
    /// "Added …" fragment). Optional so pre-existing docs stay readable.
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    /// App version the device's engine last booted with — fleet staleness at a
    /// glance (Devices page). Optional so pre-existing docs stay readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Cypher-owned child-chat metadata (navigable Cypher child subagent chats).
/// Stored ADDITIVELY on the synced `Chat` row by the engine's `StartSubagent`
/// bridge — never assumed from pi. A row with `child: Some(..)` is a child
/// chat: hidden from the root sidebar/overview, reachable only through the
/// parent's Subagents inspector, and re-openable after the run completes
/// (the durable row is what keeps a completed child navigable even after the
/// parent's live `cypher.subagents.v1` snapshot goes empty or the parent
/// restarts). The persisted profile (system prompt / tools / model /
/// thinking) is what later direct turns in the child chat re-apply.
///
/// Deliberately NO host-local state here: the messaging channel root (an
/// absolute `/tmp/pi-subagents-messages/...` path) is host-local, stale after
/// a reboot, and outside this sync/ownership boundary — it is kept in a
/// local engine runtime map only long enough for the initial queued run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildChat {
    /// The parent chat whose Inspector spawned this child.
    pub parent_chat_id: String,
    /// The parent's `cypher.subagents.v1` run id this child answers to
    /// (extension-local uuid; the deterministic idempotence key with
    /// `parent_chat_id`).
    pub parent_run_id: String,
    /// Subagent name.
    pub agent: String,
    /// Task text (bounded at the bridge, ≤500 chars like the status board).
    pub task: String,
    /// How the run was launched (sync/async/message).
    pub mode: SubagentRunMode,
    /// The parent tool call id this run answers to (sync/async) — the durable
    /// link to the parent's transcript part. Persisted so the Inspector can
    /// match the parent's doc-only row to this child even after the parent's
    /// live `cypher.subagents.v1` snapshot is gone or the parent restarted
    /// (the panel matches by `parent_run_id` first, `tool_call_id` second).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Persisted child agent profile — reapplied on later child turns.
    pub profile: ChildAgentProfile,
}

/// The persisted subagent agent profile (the `agents/<name>.md` frontmatter
/// and body the parent extension reads): system prompt, tool allowlist and
/// model/thinking. Deliberately a bounded struct, never an arbitrary env map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildAgentProfile {
    pub system_prompt: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// A read-only profile (`readonly: true`, or the call asked for one): the
    /// child's bash runs in a read-only sandbox on every runtime (project
    /// files not writable, temp dirs writable; the runtime's policy refuses
    /// writes and running outside the sandbox). Absent on older rows: false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

/// A synced (device, folder) pair — the unit of organization in the sidebar.
/// Sessions belong to exactly one space; the space fixes their host device and
/// base cwd. Folders need not be git repos: `git_detected` is stamped by the
/// owning device (SpacesSync) and gates branch pickers / the diff sidebar on
/// every device without an RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub id: String,
    /// Owning device — fixed at create, immutable.
    pub device_id: String,
    /// Absolute folder path on the owning device.
    pub path: String,
    /// User rename; absent ⇒ display = basename(path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Owner-stamped: is `path` inside a git work tree?
    #[serde(default)]
    pub git_detected: bool,
    /// Owner-stamped freshness timestamp of the last git check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_checked_at: Option<DateTime<Utc>>,
    /// Owner-stamped when git: canonical checkout identity of the space root
    /// (sha256(deviceId ‖ NUL ‖ git_dir)) — diff grouping key for root sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// User pin: pinned projects sort to the top of the sidebar (synced).
    #[serde(default)]
    pub pinned: bool,
    /// Sidebar glyph key (synced); `None` = the default folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Sidebar glyph colour key (synced); `None` = the text colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl Space {
    /// Name override, else basename(path), else the path itself.
    /// Lives here (proto) so UI and engine agree on the derivation.
    pub fn display_name(&self) -> &str {
        if let Some(name) = self.name.as_deref()
            && !name.trim().is_empty()
        {
            return name;
        }
        let trimmed = self.path.trim_end_matches(['/', '\\']);
        trimmed
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.path)
    }
}

/// Per-session Computer Use configuration stored additively on [`ChatConfig`].
///
/// - Absent (`None` on [`ChatConfig::computer_use`]): inherit global Computer Use
///   setting in Mode A ("Follow chat" / direct `desktop_*` tools).
/// - `enabled: false`: omit desktop tools for this chat.
/// - `enabled: true, model: None`: Mode A ("Follow chat" / direct `desktop_*` tools).
/// - `enabled: true, model: Some(...)`: Mode B (dedicated fast sub-runner exposed
///   to the main session solely via `desktop_run`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatComputerUseConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningLevel>,
    /// Per-session background-only override (`None` inherits host `ComputerUseSettings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_only: Option<bool>,
    /// Per-session virtual cursor overlay override (`None` inherits host `ComputerUseSettings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cursor: Option<bool>,
}

impl ChatComputerUseConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            harness: None,
            model: None,
            reasoning: None,
            background_only: None,
            show_cursor: None,
        }
    }

    pub fn follow_chat() -> Self {
        Self {
            enabled: true,
            harness: None,
            model: None,
            reasoning: None,
            background_only: None,
            show_cursor: None,
        }
    }

    pub fn dedicated(
        harness: Option<HarnessId>,
        model: impl Into<String>,
        reasoning: Option<ReasoningLevel>,
    ) -> Self {
        Self {
            enabled: true,
            harness,
            model: Some(model.into()),
            reasoning,
            background_only: None,
            show_cursor: None,
        }
    }

    /// Trimmed non-empty dedicated model id, if configured.
    pub fn dedicated_model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    }

    /// True when enabled and configured with a non-empty dedicated model (Mode B).
    pub fn is_dedicated_model(&self) -> bool {
        self.enabled && self.dedicated_model().is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConfig {
    pub harness: HarnessId,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    #[serde(default)]
    pub model_options: serde_json::Map<String, serde_json::Value>,
    pub sandbox: SandboxLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_use: Option<ChatComputerUseConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    /// Owning (host) device.
    pub device_id: String,
    pub title: Option<String>,
    pub archived: bool,
    /// User pin: pinned sessions sort to the top of their project (synced).
    #[serde(default)]
    pub pinned: bool,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    /// Canonical id of the repo checkout/worktree this chat operates in.
    pub checkout_id: Option<String>,
    pub config: Option<ChatConfig>,
    pub last_message_preview: Option<String>,
    pub last_message_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Harness-native session id of the chat's latest run — engine-owned resume
    /// continuity across engine restarts (zeron's `chats.harness_session_id`).
    /// Empty string = explicit
    /// "do not resume" tombstone after a rejected resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session_id: Option<String>,
    /// Cwd the harness session was created under. Harness session stores are
    /// cwd-scoped (claude keys conversations by project directory), so resume
    /// is only injected when the next run launches from the same cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session_cwd: Option<String>,
    /// The space this chat belongs to. Invariant: `Some` for every UI-created
    /// chat; rows with a missing/dangling space id are not rendered (the host
    /// device's repair sweep deletes its own danglers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// Synced LWW seen marker — compared against `last_message_at` to derive
    /// the "completed (finished but unseen)" indicator. Reading a chat on any
    /// device clears the badge everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Which sync room generation serves this chat (docs/design/chat2-sync.md M2):
    /// `None`/1 = legacy s2 loro room, 2 = chat2 dumb relay. The HOST flips
    /// this in the same breath as seeding the chat2 checkpoint; every device
    /// dials the room the registry names. Per-chat and instantly revertible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_gen: Option<u32>,
    /// Cypher-owned child-chat metadata. `Some` ⇒ this chat is a navigable
    /// Cypher child subagent chat (hidden from the root sidebar/overview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<ChildChat>,
    /// Agent-bot marker. `Some` ⇒ this is a bot's own conversation, shown in
    /// the sidebar's bot strip instead of a project and visible to no bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<crate::BotChat>,
    /// A memory consolidation pass's chat (docs/design/memory.md §6):
    /// hidden everywhere, run with only the memory tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<crate::MemoryChat>,
    /// The workspace that started this session for one of its plans
    /// (docs/design/agent-bots.md §6.3). It stays an ordinary coding
    /// session in its project, but belongs to that workspace: the Sessions
    /// view leaves it out and the workspace lists it under its project.
    /// Written once by the workspace's host; a row without it predates the
    /// field or is the owner's own session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<ChatStartedBy>,
    /// Which runtime a chat's harness id runs on, when that is not the id's
    /// only one (docs/design/runtimes.md §9, D1). [`CLAUDE_SDK_RUNTIME`]
    /// marks a `claude-code` chat of the native Claude runtime (the Agent
    /// SDK); a `claude-code` chat without it is a legacy one, which stays
    /// retired. Written once by the host when it creates the chat's first
    /// run; clients that predate the field ignore it, and an upsert from one
    /// never clears it (written only when set, like `startedBy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// End-to-end encryption (docs/design/e2e-chats.md §9.2, §11), read
    /// from the row's `e2e` and `encryptRequestedAt` fields: `None` for a
    /// plaintext chat nobody asked to encrypt. Derived on read; the chat
    /// writers never write it back (the host owns `e2e`, the owner
    /// `encryptRequestedAt` through `encryptChat` / `cancelEncryptChat`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<EncryptionMark>,
}

/// What a chat row says about its encryption ([`Chat::encryption`]). On
/// the wire a camelCase string: `"on"`, `"converting"`, `"requested"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EncryptionMark {
    /// `e2e.state = "on"`: the content lives sealed in the chat's `e2e1`
    /// room; clients mark it with the lock.
    On,
    /// `e2e.state = "converting"`: its host is moving it (§9.3 steps 2–3);
    /// it is still plaintext.
    Converting,
    /// `encryptRequestedAt` is set and the row has no `e2e` yet: the owner
    /// asked, the host hasn't started.
    Requested,
    /// A state a newer version wrote: shown as nothing.
    #[serde(other)]
    Other,
}

impl EncryptionMark {
    /// The mark of a row with `state` (its `e2e.state`, when it has one)
    /// and `requested` (`encryptRequestedAt` is set). Pure.
    pub fn of(state: Option<&str>, requested: bool) -> Option<Self> {
        match state {
            Some("on") => Some(Self::On),
            Some("converting") => Some(Self::Converting),
            Some(_) => Some(Self::Other),
            None => requested.then_some(Self::Requested),
        }
    }
}

impl Chat {
    /// The chat is end-to-end encrypted ([`EncryptionMark::On`]).
    pub fn encrypted(&self) -> bool {
        self.encryption == Some(EncryptionMark::On)
    }
}

/// [`Chat::runtime`] of a native Claude runtime chat.
pub const CLAUDE_SDK_RUNTIME: &str = "claude-sdk";

/// The provider id of the Claude subscription's models on the wire: a
/// catalogue row or a chat's pick `claude-bridge/<Claude Code model id>`.
/// The name is the retired pi-claude-bridge's (Pi's provider of the
/// subscription until phase 4b, docs/design/runtimes.md §15.14), kept
/// because every shipped client lists, picks and names Claude models by it:
/// the host lists the Claude runtime's models under it in Pi's catalogue and
/// runs any pick of it on the Claude runtime.
pub const CLAUDE_SUBSCRIPTION_PROVIDER: &str = "claude-bridge";

/// The Claude Code model a Claude-subscription pick names: `claude-bridge/<id>`
/// → `<id>`. `None` for any other provider's model (or a bare id).
pub fn claude_subscription_model(model: &str) -> Option<&str> {
    model
        .strip_prefix(CLAUDE_SUBSCRIPTION_PROVIDER)?
        .strip_prefix('/')
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// The provider id of Antigravity's models on the wire: a catalogue row or a
/// session choice `antigravity/<Antigravity model id>`.
pub const ANTIGRAVITY_PROVIDER: &str = "antigravity";

/// The Antigravity model an Antigravity pick names: `antigravity/<id>` → `<id>`.
/// `None` for any other provider's model (or a bare id).
pub fn antigravity_model(model: &str) -> Option<&str> {
    model
        .strip_prefix(ANTIGRAVITY_PROVIDER)?
        .strip_prefix('/')
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// Who started a session when a workspace did ([`Chat::started_by`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStartedBy {
    pub bot_id: String,
    /// The plan it was started for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
}

impl Chat {
    /// True for a session a workspace started: listed in that workspace,
    /// not in the Sessions view.
    pub fn is_workspace_session(&self) -> bool {
        self.started_by.is_some()
    }

    /// The workspace a chat belongs to and is shown in, when it is one of a
    /// workspace's sessions in a project: a session one of its plans
    /// started, or a project routine's session.
    pub fn workspace_session_of(&self) -> Option<&str> {
        if let Some(by) = &self.started_by {
            return Some(&by.bot_id);
        }
        self.bot
            .as_ref()
            .filter(|marker| matches!(marker.thread, crate::BotThread::RoutineSession { .. }))
            .map(|marker| marker.bot_id.as_str())
    }

    /// True for a `claude-code` chat of the native Claude runtime
    /// ([`Chat::runtime`]); a legacy `claude-code` chat is not.
    pub fn is_claude_native(&self) -> bool {
        self.runtime.as_deref() == Some(CLAUDE_SDK_RUNTIME)
    }

    /// True for a chat a runtime of this release drives: a Pi chat or a
    /// native Claude chat (`claude-code` marked [`CLAUDE_SDK_RUNTIME`]).
    /// Every client may send to it, steer and stop it, answer its questions,
    /// pick its model and effort and comment on it. A legacy chat (an
    /// unmarked `claude-code` one, codex, mock) is read-only on the phone;
    /// the desktop hands it off on its next send (docs/design/runtimes.md
    /// §8). The rule is `protocol/vectors/chat-controls-v1.json`, run by
    /// both clients.
    pub fn is_controllable(&self) -> bool {
        match self.config.as_ref().map(|config| config.harness) {
            Some(HarnessId::Pi) => true,
            Some(HarnessId::ClaudeCode) => self.is_claude_native(),
            // docs/design/antigravity.md §Q1: a host of this release drives
            // it (agy's own /compact, §Q6).
            Some(HarnessId::Antigravity) => true,
            _ => false,
        }
    }

    /// True for a chat whose host can fork it or restart it from a message
    /// (`ForkSession` / `RewindSession`): a Pi chat, or a native Claude chat,
    /// which the host forks through its CC session (docs/design/runtimes.md
    /// §9). Same vector, `fork`.
    pub fn is_forkable(&self) -> bool {
        // An Antigravity chat too (docs/design/antigravity.md §9): agy's
        // `session/fork` after the newest answer, else a fresh session
        // briefed with the kept transcript.
        self.is_controllable()
    }

    /// True for a chat whose composer offers Compact (the context ring's
    /// click, which sends `/compact`): a Pi chat, or a native Claude chat,
    /// whose `/compact` is Claude Code's own, passed through by the driver
    /// (docs/design/runtimes.md §15.12). Same vector, `compact`.
    pub fn is_compactable(&self) -> bool {
        self.is_controllable()
    }

    /// True for a bot's own conversation (see [`crate::BotChat`]).
    pub fn is_bot(&self) -> bool {
        self.bot.is_some()
    }

    /// True for a memory consolidation pass's chat.
    pub fn is_memory_pass(&self) -> bool {
        self.memory.is_some()
    }

    /// True for a Cypher-hosted child subagent chat (engine-owned child
    /// relation — see [`ChildChat`]). Child chats are hidden from the root
    /// sidebar/overview and reached only through the parent's Inspector.
    pub fn is_child(&self) -> bool {
        self.child.is_some()
    }

    /// The parent chat id, when this is a child chat.
    pub fn parent_chat_id(&self) -> Option<&str> {
        self.child.as_ref().map(|c| c.parent_chat_id.as_str())
    }

    /// True for a conversation the user sees and follows in the app: a
    /// root session, or a workspace's own chat with its owner. Archived
    /// chats, child subagent chats, memory passes and every hidden bot
    /// thread (work, routine, peer and routine-session threads) are not —
    /// they must neither chime nor count on the Dock badge, since nothing
    /// in the main UI would show why. A session a workspace started is not
    /// either: its workspace reports on it, and only its questions reach
    /// the owner directly ([`Self::is_workspace_session`]).
    pub fn is_user_facing(&self) -> bool {
        !self.archived
            && !self.is_child()
            && !self.is_memory_pass()
            && !self.is_workspace_session()
            && self
                .bot
                .as_ref()
                .is_none_or(|marker| marker.is_owner_chat())
    }
}

impl Chat {
    /// True for a quick chat: a project-less chat running in a host-minted
    /// scratch folder (see [`crate::scratch`]). Deleting the chat removes
    /// that folder on the host.
    pub fn is_scratch(&self) -> bool {
        self.space_id.is_none()
            && self
                .cwd
                .as_deref()
                .is_some_and(|cwd| crate::scratch::is_scratch_cwd_for(cwd, &self.id))
    }
}

impl Chat {
    /// True when the chat has activity the user hasn't seen on any device.
    pub fn unseen(&self) -> bool {
        match (self.last_message_at, self.last_seen_at) {
            (Some(msg), Some(seen)) => msg > seen,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

/// Display status for a chat row/tab: the four user-facing states plus a
/// distinct Errored. Derived — never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatIndicator {
    Working,
    AwaitingInput,
    Errored,
    /// Finished running (or errored out) but not seen yet on any device.
    /// Applies to user-facing sessions and workspace owner Topic chats;
    /// workspace-managed project sessions (`Chat::workspace_session_of().is_some()`,
    /// i.e. `started_by` workers and `BotThread::RoutineSession` runs) settle
    /// straight to [`Self::Idle`] because the workspace reports their outcomes
    /// to Topics / Work / Routines.
    Completed,
    Idle,
}

/// Derive the display status. `live` must already be staleness-gated by the
/// caller (the UI's 45s window) — pass `None` for a stale/absent session row.
///
/// Workspace-managed project sessions (`started_by` plan/delegate workers and
/// `BotThread::RoutineSession` runs — [`Chat::workspace_session_of`]) settle
/// straight to [`ChatIndicator::Idle`] instead of [`ChatIndicator::Completed`]:
/// their outcomes are reported by the workspace to Topics / Work / Routines,
/// matching [`Chat::is_user_facing`] and `AppState::attention_count`. Live
/// `Working`, `AwaitingInput`, and unseen `Errored` states are preserved.
pub(crate) fn chat_indicator(chat: &Chat, live: Option<&Session>) -> ChatIndicator {
    // An open question wins over the row's status: a run that died under
    // it leaves the row Idle while the question stays answerable.
    match live.map(|s| {
        if s.asking.is_some() {
            SessionStatus::AwaitingInput
        } else {
            s.status
        }
    }) {
        Some(SessionStatus::Working) => ChatIndicator::Working,
        Some(SessionStatus::AwaitingInput) => ChatIndicator::AwaitingInput,
        Some(SessionStatus::Errored) if chat.unseen() => ChatIndicator::Errored,
        _ if chat.unseen() && chat.workspace_session_of().is_none() => ChatIndicator::Completed,
        _ => ChatIndicator::Idle,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionStatus {
    Idle,
    Working,
    AwaitingInput,
    Errored,
}

/// Live run status for a chat — drives the Working indicator and sidebar status dots.
/// Staleness-checked client-side against `updated_at` so a crashed backend never shows
/// an eternal "Working".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub chat_id: String,
    pub device_id: String,
    pub status: SessionStatus,
    pub started_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    /// Live subagent runs for this chat (pi `cypher.subagents.v1` projection —
    /// the extension publishes snapshots, the engine mirrors them here).
    /// Transient run state: never transcript content, never a status driver
    /// (the UI merges it with the doc's own tool parts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<SubagentRun>,
    /// Latest context-window occupancy the agent reported (the composer's
    /// context ring). The host's own `WatchSessions` sees every reading; the
    /// workspace registry row gets it on the row's next write while a turn
    /// runs, and at once on a settled row, so other devices' rings trail a
    /// running turn slightly. `None` until the host has measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    /// Live output throughput of the running turn (pi `cypher.throughput.v1`
    /// — the working trailer's tok/s). The host's own `WatchSessions` sees
    /// every reading; the registry row gets the latest one on its next write
    /// (the 20s freshness touch or a transition), so other devices' trailers
    /// trail the host's. A settled or newly started turn drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput: Option<Throughput>,
    /// A context recovery under way (the transcript's recovery spinner).
    /// Written to the registry row when it starts, moves on and ends, so other
    /// devices see it too; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<crate::RecoveryProgress>,
    /// A long turn's narrated progress (the working trailer's progress bar):
    /// written by a cheap model once the turn has run a minute, refreshed
    /// every half minute. Belongs to one turn like `throughput` — a settled
    /// or newly started turn drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<RunProgress>,
    /// The latest extension notice ([`crate::AgentEvent::Notice`]): the
    /// status strip's quiet line while it is live. Transient run state —
    /// never transcript content; a new notice replaces it, and a turn that
    /// starts after it expired drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<crate::SessionNotice>,
    /// The question this chat waits on, while one is open: an unresolved
    /// input request in its doc (a permission prompt or an `ask_user`
    /// question), its own or a subagent's mirrored into it. Set by the host
    /// when the question is asked and cleared when it is answered,
    /// withdrawn or dies with its run, so it holds whatever `updated_at`
    /// says: a question open across an engine restart or on a device gone
    /// offline is still open (docs/design/plan-asks.md). Rows from hosts
    /// that don't write it read `None` and fall back to the status +
    /// freshness rule ([`crate::view::session_ask`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asking: Option<SessionAsk>,
}

/// The open question on a session row ([`Session::asking`]): the newest
/// unresolved input request in the chat's doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAsk {
    /// The doc's `MessagePart::Input` request id (the mirror's own id for
    /// a forwarded question): a new id is a new question.
    pub request_id: String,
    /// Epoch milliseconds (the registry's time unit, here as on the wire).
    pub asked_at: i64,
    /// What a permission prompt asks to do; `None` for a question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<crate::PermissionPromptKind>,
    /// A permission prompt's tone ([`crate::PermissionPrompt::tone`], the
    /// card header's rule): the icon Needs you draws for the item, a shield
    /// or a warning triangle in neutral ink. `None` for a question, and on
    /// a row from an engine before it (read as neutral).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::agent::lenient_tone"
    )]
    pub tone: Option<crate::PermissionTone>,
    /// The subagent that asked, when the question was forwarded from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by: Option<String>,
    /// The child chat the question was asked in, when this row only
    /// mirrors it (the child's own row carries it too): a reader that
    /// reports questions once per root skips the child's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_chat_id: Option<String>,
    /// Set when what waits on the owner is the chat's blocked goal, not an
    /// input request ([`SessionAsk::for_goal`]): the Needs you card shows
    /// it with the goal strip's actions. Older readers ignore the key and
    /// see an open question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalAsk>,
}

/// A blocked goal on a session row ([`SessionAsk::goal`]), as Needs you
/// shows it (docs/design/commands.md §14.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalAsk {
    /// The goal's id (it rotates on edit and resume).
    pub goal_id: String,
    pub objective: String,
    /// The blocker's reason (`goal_blocked`'s, or the engine's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The request id prefix of a goal's ask ([`SessionAsk::for_goal`]).
pub const GOAL_ASK_PREFIX: &str = "goal:";

impl SessionAsk {
    /// What a chat's goal asks of the owner, if anything: a blocked goal
    /// waits on them (answer, edit or clear it) exactly as a question does,
    /// so the session row carries it as its `asking` and every Needs you
    /// reader (board items, the Worker's pushes, the phone) lists it. The
    /// request id is stable while the goal stays blocked under one id:
    /// `goal:<goal id>`.
    pub fn for_goal(goal: &crate::ChatGoal) -> Option<SessionAsk> {
        goal.needs_owner().then(|| SessionAsk {
            request_id: format!("{GOAL_ASK_PREFIX}{}", goal.id),
            asked_at: goal.updated_at,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: Some(GoalAsk {
                goal_id: goal.id.clone(),
                objective: goal.objective.clone(),
                reason: goal.stopped_reason.clone(),
            }),
        })
    }
}

/// A cheap model's reading of how far a long turn has got. An estimate for
/// the user's eyes only — nothing drives off it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunProgress {
    /// 0–100.
    pub percent: u8,
    /// What the agent is doing now, one short line.
    pub current: String,
    /// The steps still to come after `current`, in order: the model's
    /// estimate, revised with every reading (may be empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<String>,
    /// How many steps remain after `current`, when the model counts more
    /// than it lists in `next`. `None` = `next` is the whole remainder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps_left: Option<u16>,
    /// The stages the turn has been through, oldest first; the last one is
    /// `current`. The host carries them over from reading to reading (the
    /// progress bar's dots).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<ProgressStage>,
    /// The most steps the turn's plan has counted — its stages and the
    /// steps left after them — at the plan's largest. The host keeps it with
    /// the stages: a reading whose plan grows past it shrinks the stages and
    /// the fill to make room for the new steps. `None` = not counted yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned: Option<u16>,
    pub updated_at: DateTime<Utc>,
}

/// One stage of a long turn: what the agent was doing, and how far the turn
/// had got (0–100) when that stage began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressStage {
    pub label: String,
    pub percent: u8,
}

/// One output-throughput reading: an ESTIMATE made from the streamed deltas
/// (text, thinking, tool-call arguments), calibrated against each finished
/// message's reported output tokens. Never token accounting — nothing
/// persists it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Throughput {
    /// Output tokens per second over the last few seconds of streaming;
    /// `None` while no message is streaming (a tool runs, the provider has
    /// not answered yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<u32>,
    /// Average speed of the turn's last finished assistant message: its
    /// reported output tokens over the time from its start to its last
    /// streamed delta. Unlike the live rate it never ages out — it is what
    /// the trailer shows between messages, on other devices (whose copy of
    /// the reading is seconds old), and for providers that deliver a
    /// message in one burst (Claude Code after a tool result).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_tokens_per_second: Option<u32>,
    /// Output tokens of the turn so far: reported for finished messages,
    /// estimated for the one still streaming.
    pub output_tokens: u64,
    /// When the host received the reading. A stream that stalls mid-message
    /// publishes nothing, so readers age the rate out against this.
    pub sampled_at: DateTime<Utc>,
}

/// Context-window occupancy: `used` tokens of a `size`-token window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
}

impl ContextUsage {
    /// Filled fraction in `0.0..=1.0`; an unknown (zero) window reads empty.
    pub fn fraction(&self) -> f32 {
        if self.size == 0 {
            return 0.0;
        }
        (self.used as f64 / self.size as f64).clamp(0.0, 1.0) as f32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub path: String,
    pub name: String,
    pub default_branch: Option<String>,
}

/// One row of `ListRefs`: a branch plus its checkout state — whether it is
/// the repo's current (main-checkout) branch and whether it is materialized
/// as a linked worktree. Drives the composer's ref picker (`current` /
/// `worktree` tags) and the checkout-kind selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRef {
    pub name: String,
    /// Checked out in the repo's MAIN folder right now.
    #[serde(default)]
    pub current: bool,
    /// Path of the linked worktree this branch is checked out in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

/// Public Git reference attached to a commit in the history graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitHistoryRefKind {
    Branch,
    Remote,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHistoryRef {
    pub kind: GitHistoryRefKind,
    pub label: String,
}

/// One topologically ordered row in the repository history graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHistoryCommit {
    pub sha: String,
    pub parent_shas: Vec<String>,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    #[serde(default)]
    pub refs: Vec<GitHistoryRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHistoryPage {
    pub commits: Vec<GitHistoryCommit>,
    pub head_sha: Option<String>,
    pub next_cursor: Option<usize>,
    pub total_count: Option<usize>,
    /// Number of commits reachable from the active checkout's HEAD.
    #[serde(default)]
    pub head_commit_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub repo_path: String,
    pub path: String,
    pub branch: String,
    /// Generated worktree folder name (`cypher/<name>` is its branch).
    #[serde(default)]
    pub name: String,
    /// Canonical checkout identity (device-scoped hash of the git dir).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_repo: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderListing {
    pub path: String,
    pub entries: Vec<FolderEntry>,
    /// True when the listing hit the entry cap.
    #[serde(default)]
    pub truncated: bool,
}

/// A workspace-relative file or directory returned by `SearchFiles`.
/// Contents deliberately never cross this boundary: mentioning a path leaves
/// the harness to read it through its normal workspace tools when needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSearchMatch {
    pub path: String,
    pub is_dir: bool,
}

/// Chat-checkout-scoped file browser. Paths are relative to cwd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileEntry {
    pub name: String,
    pub is_dir: bool,
    /// Regular files: the size in bytes. Absent from older engines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Last modification as Unix milliseconds. Absent from older engines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
}

/// Device-local Pi model for all automatic session titles. None preserves the
/// automatic small-model policy; a chosen model is never replaced on retries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleModelSettings {
    pub model: Option<String>,
    /// Read only, from the host (never saved). Round 7 (audit A13): an
    /// Antigravity chat's title found no model to run on. Never set since agy
    /// round 8, where every chat's helper has a model (its provider's small
    /// one, else its own); kept so an older desktop decodes the reply.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agy_unserved: bool,
}

/// Device-local instructions appended to every chat's system prompt
/// (Settings → Agents → System prompt): the agent dir's `APPEND_SYSTEM.md`,
/// which Pi reads and the Claude runtime passes as Claude Code's appended
/// prompt (a run that appends a prompt of its own replaces it, on both).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppendSystemPrompt {
    /// Empty when the file is absent; saving empty text removes it.
    pub text: String,
    /// Where the file lives on the device — display only.
    pub path: String,
}

impl AppendSystemPrompt {
    /// Larger text is refused: it rides every turn of every chat.
    pub const MAX_BYTES: usize = 64 * 1024;
}

/// One folder a chat's Files and Changes panels or read-only previews may open
/// (`ListChatFileRoots`).
///
/// A session has its checkout first, plus any session-scoped read-only folder
/// grants added via `GrantChatReadRoot`. A workspace's own chat has its private
/// folder first, then each project its scope grants on the workspace's host
/// device, then any session-scoped read-only folder grants. The file RPCs
/// address a project root by passing its `spaceId` as `rootSpaceId`, or a
/// read-only grant by passing its `grantId` as `rootGrantId`; the
/// path-addressed git RPCs take `path` as their `cwd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatFileRoot {
    /// `None` for the chat's own folder (the default root) or a session-scoped
    /// read-only grant; a granted project's space id otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// Session-scoped read-only grant id (`GrantChatReadRoot`); `None` for the
    /// default root and workspace project roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// True for session-scoped read-only folder grants (`GrantChatReadRoot`).
    /// Omitted on the wire when false so older clients see the exact previous shape.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// The project's display name, the workspace's name for its own folder,
    /// or the granted folder's basename.
    pub name: String,
    /// Canonical absolute folder on the chat's host device.
    pub path: String,
    /// The checkout identity `WatchCheckoutDiffs` reports this folder under,
    /// when it is known to be a git checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirectory {
    pub entries: Vec<WorkspaceFileEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileContent {
    pub text: Option<String>,
    pub bytes: u64,
    /// Binary and non-UTF-8 files have no text preview.
    pub binary: bool,
    pub truncated: bool,
}

/// `WriteWorkspaceFile` reply: the size of the file after the replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileWritten {
    pub bytes: u64,
}

/// `ReadWorkspaceFileChunk` reply: one base64 slice of a regular file's
/// bytes (image previews, hex views).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileChunk {
    pub data: String,
    pub offset: u64,
    pub next_offset: u64,
    /// The file's whole size when the slice was read.
    pub bytes: u64,
    pub done: bool,
    /// Unix milliseconds — a reader compares it across slices to notice a
    /// file rewritten mid-read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
}

/// Reply of the workspace entry mutations (create, chunked write, move,
/// copy, delete).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEntryChanged {
    /// The entry's relative path after the change.
    pub path: String,
    /// Chunked writes: the file's size after the slice.
    #[serde(default)]
    pub bytes: u64,
    /// Deletes: moved to the host's Trash rather than removed.
    #[serde(default)]
    pub trashed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFileSummary {
    pub path: String,
    /// Previous path for renames/copies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    #[serde(default)]
    pub binary: bool,
}

/// The files one round of a conversation changed — from the prompt that set
/// the agent working to the moment it settled — recorded by the chat's host
/// on the round's last assistant entry. `base` and `head` are `git write-tree`
/// snapshots of the checkout (tracked + untracked, unignored) taken at the
/// round's start and end, so the round's diff stays readable after later
/// rounds moved the tree on (until `git gc` prunes the unreferenced trees).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnChanges {
    /// Canonical checkout root on the host device.
    pub cwd: String,
    pub base: String,
    pub head: String,
    /// At most [`TurnChanges::MAX_FILES`] files, in git's path order.
    pub files: Vec<DiffFileSummary>,
    /// Every changed file, including any `files` leaves out.
    pub file_count: u32,
    pub additions: u32,
    pub deletions: u32,
}

impl TurnChanges {
    /// The per-file list a doc entry carries; the totals still cover the rest.
    pub const MAX_FILES: usize = 100;
}

/// Working-tree diff for a checkout — latest-only sidecar, 3MiB patch cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutDiff {
    pub checkout_id: String,
    pub device_id: String,
    pub cwd: String,
    pub patch: String,
    pub files: Vec<DiffFileSummary>,
    pub additions: u32,
    pub deletions: u32,
    /// True when the patch was truncated at the byte cap ("Partial snapshot").
    pub truncated: bool,
    pub checksum: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetCheckoutFileDiffTextRequest {
    pub checkout_id: String,
    pub cwd: String,
    pub path: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Pinned commit for History's per-commit diff scope. When present, the
    /// source pair is read from the commit parent and this commit, never from
    /// the live working tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    /// The tree pair of a recorded round ([`TurnChanges`]) for the `trees`
    /// mode: both sources are immutable Git blobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tree: Option<String>,
    pub diff_checksum: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutFileDiffText {
    pub diff_checksum: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_content_hash: Option<String>,
    pub binary: bool,
    pub truncated: bool,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    /// GitHub/WorkOS profile picture, when the identity provider returned one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum AuthState {
    SignedOut,
    NeedsOrganization {
        user: UserProfile,
    },
    #[serde(rename_all = "camelCase")]
    SignedIn {
        user: UserProfile,
        org_id: Option<String>,
    },
}

/// An open PTY session on the owning device (`OpenTerminal` reply).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSession {
    pub id: String,
    pub cwd: String,
    /// Shell basename (`zsh`, `bash`, …) for the tab label.
    pub shell: String,
}

/// One `SubscribeTerminal` stream item. `seq` is a per-terminal monotonic counter
/// used for replay resumption (`afterSeq`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TerminalEvent {
    /// Output chunk; `data` is base64 (PTY output is raw bytes, not valid UTF-8).
    Data { seq: u64, data: String },
    #[serde(rename_all = "camelCase")]
    Exit {
        seq: u64,
        exit_code: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An older row has no `readOnly` (a writer); a writer's row never gains one.
    #[test]
    fn a_child_profile_is_read_only_only_when_it_says_so() {
        let old: ChildAgentProfile =
            serde_json::from_str(r#"{"systemPrompt":"p","tools":["bash"]}"#).unwrap();
        assert!(!old.read_only);
        assert!(!serde_json::to_string(&old).unwrap().contains("readOnly"));
        let reviewer: ChildAgentProfile =
            serde_json::from_str(r#"{"systemPrompt":"p","readOnly":true}"#).unwrap();
        assert!(reviewer.read_only);
        assert!(
            serde_json::to_string(&reviewer)
                .unwrap()
                .contains("\"readOnly\":true")
        );
    }

    #[test]
    fn the_encryption_mark_reads_the_row_and_survives_a_newer_state() {
        assert_eq!(
            EncryptionMark::of(Some("on"), true),
            Some(EncryptionMark::On)
        );
        assert_eq!(
            EncryptionMark::of(Some("converting"), true),
            Some(EncryptionMark::Converting)
        );
        assert_eq!(
            EncryptionMark::of(None, true),
            Some(EncryptionMark::Requested)
        );
        assert_eq!(EncryptionMark::of(None, false), None);
        assert_eq!(
            EncryptionMark::of(Some("rekeying"), false),
            Some(EncryptionMark::Other)
        );
        // A chats frame from a newer engine still decodes.
        let mark: EncryptionMark = serde_json::from_value(serde_json::json!("rekeying")).unwrap();
        assert_eq!(mark, EncryptionMark::Other);
        assert_eq!(
            serde_json::to_value(EncryptionMark::Requested).unwrap(),
            "requested"
        );
    }

    #[test]
    fn checkout_file_diff_text_contract_is_camel_case() {
        let request = GetCheckoutFileDiffTextRequest {
            checkout_id: "checkout".into(),
            cwd: "/repo".into(),
            path: "src/lib.rs".into(),
            mode: "branch".into(),
            base_ref: Some("main".into()),
            chat_id: None,
            commit_sha: Some("deadbeef".into()),
            base_tree: Some("1111".into()),
            target_tree: Some("2222".into()),
            diff_checksum: "abc".into(),
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["checkoutId"], "checkout");
        assert_eq!(value["diffChecksum"], "abc");
        assert_eq!(value["commitSha"], "deadbeef");
        assert_eq!(value["baseTree"], "1111");
        assert_eq!(value["targetTree"], "2222");
        assert_eq!(
            serde_json::from_value::<GetCheckoutFileDiffTextRequest>(value).unwrap(),
            request
        );
    }

    #[test]
    fn chat_file_root_wire_is_camel_case_and_omits_the_default_root_id() {
        let own = ChatFileRoot {
            space_id: None,
            grant_id: None,
            read_only: false,
            name: "Billing".into(),
            path: "/data/bots/b1".into(),
            checkout_id: None,
        };
        assert_eq!(
            serde_json::to_value(&own).unwrap(),
            serde_json::json!({"name": "Billing", "path": "/data/bots/b1"})
        );
        // Older wire payloads without `grantId` / `readOnly` deserialize cleanly.
        assert_eq!(
            serde_json::from_value::<ChatFileRoot>(serde_json::json!({
                "name": "Billing",
                "path": "/data/bots/b1"
            }))
            .unwrap(),
            own
        );

        let project = ChatFileRoot {
            space_id: Some("sp-1".into()),
            grant_id: None,
            read_only: false,
            name: "cypher".into(),
            path: "/src/cypher".into(),
            checkout_id: Some("c1".into()),
        };
        let value = serde_json::to_value(&project).unwrap();
        assert_eq!(value["spaceId"], "sp-1");
        assert_eq!(value["checkoutId"], "c1");
        assert!(value.get("grantId").is_none());
        assert!(value.get("readOnly").is_none());
        assert_eq!(
            serde_json::from_value::<ChatFileRoot>(value).unwrap(),
            project
        );

        let granted = ChatFileRoot {
            space_id: None,
            grant_id: Some("grant-1".into()),
            read_only: true,
            name: "shots".into(),
            path: "/tmp/shots".into(),
            checkout_id: None,
        };
        let value = serde_json::to_value(&granted).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "grantId": "grant-1",
                "readOnly": true,
                "name": "shots",
                "path": "/tmp/shots"
            })
        );
        assert_eq!(
            serde_json::from_value::<ChatFileRoot>(value).unwrap(),
            granted
        );
    }

    #[test]
    fn user_profile_avatar_url_round_trips_and_stays_optional() {
        let with_avatar = UserProfile {
            id: "u1".into(),
            email: "a@b.c".into(),
            name: Some("Ann".into()),
            avatar_url: Some("https://avatars.example.com/a.png".into()),
        };
        let value = serde_json::to_value(&with_avatar).unwrap();
        assert_eq!(value["avatarUrl"], "https://avatars.example.com/a.png");
        assert_eq!(
            serde_json::from_value::<UserProfile>(value).unwrap(),
            with_avatar
        );

        // Absent (older engines / pre-avatar wire) and explicit null both
        // deserialize to `None` — old session payloads stay readable.
        for wire in [
            serde_json::json!({"id": "u1", "email": "a@b.c"}),
            serde_json::json!({"id": "u1", "email": "a@b.c", "avatarUrl": null}),
        ] {
            let parsed: UserProfile = serde_json::from_value(wire).unwrap();
            assert_eq!(parsed.avatar_url, None);
        }

        // `None` omits the key from the wire (small, and old viewports that
        // don't know `avatarUrl` are unaffected).
        let no_avatar = UserProfile {
            id: "u1".into(),
            email: "a@b.c".into(),
            name: None,
            avatar_url: None,
        };
        let value = serde_json::to_value(&no_avatar).unwrap();
        assert!(value.get("avatarUrl").is_none());

        // The AuthState envelope carries it through too.
        let state = AuthState::SignedIn {
            user: with_avatar.clone(),
            org_id: Some("org_1".into()),
        };
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(
            value["user"]["avatarUrl"],
            "https://avatars.example.com/a.png"
        );
        assert_eq!(serde_json::from_value::<AuthState>(value).unwrap(), state);
    }
    #[test]
    fn chat_config_computer_use_round_trips_and_stays_backward_compatible() {
        // Legacy JSON without `computerUse` deserializes cleanly with `None`,
        // and serializing with `None` omits the key.
        let legacy = serde_json::json!({
            "harness": "pi",
            "model": "openai-codex/gpt-5.4",
            "reasoning": "high",
            "modelOptions": {},
            "sandbox": "workspace-write"
        });
        let decoded: ChatConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.computer_use, None);
        let reencoded = serde_json::to_value(&decoded).unwrap();
        assert!(
            reencoded.get("computerUse").is_none(),
            "computerUse key must be omitted when None: {reencoded}"
        );

        // Disabled per-session override omits optional harness/model/reasoning keys.
        let disabled = ChatConfig {
            computer_use: Some(ChatComputerUseConfig::disabled()),
            ..decoded.clone()
        };
        assert!(!disabled.computer_use.as_ref().unwrap().is_dedicated_model());
        let disabled_json = serde_json::to_value(&disabled).unwrap();
        assert_eq!(
            disabled_json["computerUse"],
            serde_json::json!({ "enabled": false })
        );
        assert_eq!(
            serde_json::from_value::<ChatConfig>(disabled_json).unwrap(),
            disabled
        );

        // Follow-chat (Mode A): enabled=true, model=None.
        let follow = ChatConfig {
            computer_use: Some(ChatComputerUseConfig::follow_chat()),
            ..decoded.clone()
        };
        assert!(!follow.computer_use.as_ref().unwrap().is_dedicated_model());
        let follow_json = serde_json::to_value(&follow).unwrap();
        assert_eq!(
            follow_json["computerUse"],
            serde_json::json!({ "enabled": true })
        );
        assert_eq!(
            serde_json::from_value::<ChatConfig>(follow_json).unwrap(),
            follow
        );

        // Dedicated model (Mode B) with cross-harness + reasoning.
        let dedicated = ChatConfig {
            computer_use: Some(ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                Some(ReasoningLevel::Low),
            )),
            ..decoded
        };
        assert!(
            dedicated
                .computer_use
                .as_ref()
                .unwrap()
                .is_dedicated_model()
        );
        let dedicated_json = serde_json::to_value(&dedicated).unwrap();
        assert_eq!(
            dedicated_json["computerUse"],
            serde_json::json!({
                "enabled": true,
                "harness": "pi",
                "model": "openai-codex/gpt-6.1-terra",
                "reasoning": "low"
            })
        );
        assert_eq!(
            serde_json::from_value::<ChatConfig>(dedicated_json).unwrap(),
            dedicated
        );

        // Blank dedicated model does not count as dedicated.
        let blank = ChatComputerUseConfig::dedicated(None, "   ", None);
        assert!(!blank.is_dedicated_model());
        assert_eq!(blank.dedicated_model(), None);

        // Per-session background_only & show_cursor round-trip and omit when None.
        let mut with_opts = ChatComputerUseConfig::follow_chat();
        with_opts.background_only = Some(true);
        with_opts.show_cursor = Some(false);
        let opts_json = serde_json::to_value(&with_opts).unwrap();
        assert_eq!(
            opts_json,
            serde_json::json!({
                "enabled": true,
                "backgroundOnly": true,
                "showCursor": false
            })
        );
        assert_eq!(
            serde_json::from_value::<ChatComputerUseConfig>(opts_json).unwrap(),
            with_opts
        );
        // Legacy JSON without backgroundOnly/showCursor decodes cleanly to None.
        let legacy_cu: ChatComputerUseConfig =
            serde_json::from_value(serde_json::json!({ "enabled": true })).unwrap();
        assert_eq!(legacy_cu.background_only, None);
        assert_eq!(legacy_cu.show_cursor, None);
    }

    #[test]
    fn antigravity_model_strips_provider_prefix_and_rejects_invalid_ids() {
        assert_eq!(
            antigravity_model("antigravity/gemini-4-neon"),
            Some("gemini-4-neon")
        );
        assert_eq!(
            antigravity_model("antigravity/gemini-4-hydrogen"),
            Some("gemini-4-hydrogen")
        );
        assert_eq!(antigravity_model("antigravity/"), None);
        assert_eq!(antigravity_model("antigravity/a/b"), None);
        assert_eq!(antigravity_model("antigravity"), None);
        assert_eq!(antigravity_model("gemini-4-neon"), None);
        assert_eq!(antigravity_model("openai-codex/gpt-6.3-astra"), None);
        assert_eq!(antigravity_model("claude-bridge/claude-opus-5-5"), None);
        assert_eq!(antigravity_model(""), None);
    }

    #[test]
    fn chat_indicator_settles_workspace_sessions_to_idle_and_keeps_user_and_topic_completed() {
        let now = Utc::now();
        let make_chat = |id: &str| Chat {
            id: id.into(),
            device_id: "mac".into(),
            title: Some(id.into()),
            archived: false,
            pinned: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: Some(now),
            created_at: now - chrono::TimeDelta::minutes(5),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: Some("sp".into()),
            last_seen_at: None,
            room_gen: None,
            child: None,
            bot: None,
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        };
        let make_session = |chat_id: &str,
                            status: SessionStatus,
                            updated_at: DateTime<Utc>,
                            asking: Option<SessionAsk>| Session {
            chat_id: chat_id.into(),
            device_id: "mac".into(),
            status,
            started_at: Some(updated_at),
            updated_at,
            subagents: Vec::new(),
            context_usage: None,
            throughput: None,
            recovery: None,
            progress: None,
            notice: None,
            asking,
        };
        let ask = || {
            Some(SessionAsk {
                request_id: "req-1".into(),
                asked_at: now.timestamp_millis(),
                permission: None,
                tone: None,
                asked_by: None,
                from_chat_id: None,
                goal: None,
            })
        };

        // Ordinary unseen user session still reports Completed.
        let mut user = make_chat("user");
        assert_eq!(user.workspace_session_of(), None);
        assert_eq!(chat_indicator(&user, None), ChatIndicator::Completed);
        assert_eq!(
            crate::view::display_status(
                &user,
                Some(&make_session(
                    "user",
                    SessionStatus::Working,
                    now - chrono::TimeDelta::seconds(300),
                    None
                )),
                now,
            ),
            ChatIndicator::Completed
        );
        user.last_seen_at = user.last_message_at;
        assert_eq!(chat_indicator(&user, None), ChatIndicator::Idle);

        // Workspace owner Topic chat (BotOrigin::Owner, BotThread::Main) stays Completed when unseen.
        let mut topic = make_chat("topic");
        topic.space_id = None;
        topic.bot = Some(crate::BotChat::owner("alpha"));
        assert_eq!(topic.workspace_session_of(), None);
        assert_eq!(chat_indicator(&topic, None), ChatIndicator::Completed);
        assert_eq!(
            chat_indicator(
                &topic,
                Some(&make_session("topic", SessionStatus::Idle, now, None))
            ),
            ChatIndicator::Completed
        );
        topic.last_seen_at = topic.last_message_at;
        assert_eq!(chat_indicator(&topic, None), ChatIndicator::Idle);

        // Workspace-managed project sessions (started_by worker + BotThread::RoutineSession)
        // settle straight to Idle while preserving Working, AwaitingInput, and unseen Errored.
        let mut worker = make_chat("worker");
        worker.started_by = Some(ChatStartedBy {
            bot_id: "alpha".into(),
            work_id: Some("w1".into()),
        });
        let mut routine_session = make_chat("routine-session");
        routine_session.bot = Some(crate::BotChat::thread(
            "alpha",
            crate::BotOrigin::Routine,
            crate::BotThread::RoutineSession {
                routine_id: "r1".into(),
            },
        ));

        for mut ws_chat in [worker, routine_session] {
            let id = ws_chat.id.clone();
            assert_eq!(ws_chat.workspace_session_of(), Some("alpha"), "{id}");
            assert!(ws_chat.unseen(), "{id}");
            assert_eq!(chat_indicator(&ws_chat, None), ChatIndicator::Idle, "{id}");
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::Idle, now, None))
                ),
                ChatIndicator::Idle,
                "{id}: idle session settles to Idle"
            );
            assert_eq!(
                crate::view::display_status(
                    &ws_chat,
                    Some(&make_session(
                        &id,
                        SessionStatus::Working,
                        now - chrono::TimeDelta::seconds(300),
                        None,
                    )),
                    now,
                ),
                ChatIndicator::Idle,
                "{id}: stale working settles to Idle"
            );
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::Working, now, None))
                ),
                ChatIndicator::Working,
                "{id}: working preserved"
            );
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::AwaitingInput, now, None))
                ),
                ChatIndicator::AwaitingInput,
                "{id}: awaiting input preserved"
            );
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::Idle, now, ask()))
                ),
                ChatIndicator::AwaitingInput,
                "{id}: open asking wins over idle"
            );
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::Errored, now, None))
                ),
                ChatIndicator::Errored,
                "{id}: unseen errored preserved"
            );
            ws_chat.last_seen_at = ws_chat.last_message_at;
            assert_eq!(
                chat_indicator(
                    &ws_chat,
                    Some(&make_session(&id, SessionStatus::Errored, now, None))
                ),
                ChatIndicator::Idle,
                "{id}: seen errored clears to Idle"
            );
        }
    }
}
