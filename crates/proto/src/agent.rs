//! Agent-side wire types: harness identity, run requests, streaming events, tool calls.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessId {
    // Retired harnesses: decode-only so legacy chats still load and sync;
    // the engine refuses to run them.
    ClaudeCode,
    Codex,
    Cursor,
    Grok,
    Hermes,
    /// The pi coding agent (pi.dev), driven over its native RPC protocol
    /// (`pi --mode rpc` — see `crates/harness/src/pi/`).
    Pi,
    /// Test harness; never shown in production pickers.
    Mock,
    /// Google's Antigravity CLI (`agy acp`, the owner's own install), driven
    /// over ACP by a Node driver in the Runtime bundle
    /// (docs/design/antigravity.md, `crates/harness/src/agy/`). Off until
    /// the owner connects it (Settings → Providers → Antigravity). Shipped
    /// clients (desktop 0.4.11, iOS b53) don't know the id: the chat row
    /// still loads with `config: None` there and shows read-only (§Q1).
    Antigravity,
}

/// `RunRequest.modelOptions` key a client sets (`true`) when the owner
/// deliberately moves a chat to another runtime (docs/design/antigravity.md
/// §Q1). Without it the host never hands an Antigravity chat off because a
/// `Run`'s harness/model differ from the chat's: a shipped client sends its
/// picker's default for a chat it can't read, which must not move the chat
/// to Pi. Rides `modelOptions` rather than a new `RunRequest` field so
/// every `RunRequest` literal (crates/ui among them) keeps compiling and old
/// hosts ignore it; the host strips it before the options reach a chat's
/// config.
pub const SWITCH_RUNTIME_OPTION: &str = "switchRuntime";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
    /// Levels of the retired Claude Code harness, still decoded from older
    /// chats and settings; Pi treats them (and `Ultra`) as max.
    Ultracode,
    Ultrathink,
}

impl ReasoningLevel {
    /// The levels a workspace may choose for a session it starts, lowest
    /// first (the retired harness's are read, never offered).
    pub const CHOOSABLE: [ReasoningLevel; 6] = [
        ReasoningLevel::Minimal,
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::XHigh,
        ReasoningLevel::Max,
    ];

    /// Its wire name: `minimal`, `low`, … `xhigh`, `max`.
    pub fn word(self) -> &'static str {
        match self {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxLevel {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

impl SandboxLevel {
    /// Strictest first.
    pub const ALL: [SandboxLevel; 3] = [
        SandboxLevel::ReadOnly,
        SandboxLevel::WorkspaceWrite,
        SandboxLevel::DangerFullAccess,
    ];

    /// Its wire name (`read-only`, `workspace-write`, `danger-full-access`),
    /// which is also what `CYPHER_PERMISSION_LEVEL` carries.
    pub fn wire(self) -> &'static str {
        match self {
            SandboxLevel::ReadOnly => "read-only",
            SandboxLevel::WorkspaceWrite => "workspace-write",
            SandboxLevel::DangerFullAccess => "danger-full-access",
        }
    }

    /// The name a person sees (docs/design/permission-control.md §4).
    pub fn label(self) -> &'static str {
        match self {
            SandboxLevel::ReadOnly => "Ask before edits",
            SandboxLevel::WorkspaceWrite => "Edit project",
            SandboxLevel::DangerFullAccess => "Full access",
        }
    }

    /// Whether it allows more than `other`.
    pub fn above(self, other: SandboxLevel) -> bool {
        let rank = |level: SandboxLevel| Self::ALL.iter().position(|l| *l == level);
        rank(self) > rank(other)
    }

    /// A level from its wire name or the permission extension's own
    /// (`read-only`, `standard`, `full-access`).
    pub fn parse(text: &str) -> Option<SandboxLevel> {
        match text.trim() {
            "read-only" => Some(SandboxLevel::ReadOnly),
            "workspace-write" | "standard" => Some(SandboxLevel::WorkspaceWrite),
            "danger-full-access" | "full-access" => Some(SandboxLevel::DangerFullAccess),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteeringMode {
    /// Steer delivered at the next step boundary within the live turn.
    StepBoundary,
    /// Steer delivered only between turns.
    TurnBoundary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub label: String,
    /// Short tagline rendered under the name in the model picker (11px muted),
    /// mirroring the Electron app's `ModelInfo.description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub options: Vec<ModelOption>,
    /// A word about the row's whole runtime group, said once in the picker's
    /// group header, not on every row (agy: the account tier's name,
    /// "Google AI Ultra"; audit A16c). Every row of a group carries the same
    /// value; clients read the first row that has one. Absent: no header
    /// detail (older hosts, and runtimes with nothing to say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub choices: Vec<ModelOptionChoice>,
    pub default_choice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionChoice {
    pub id: String,
    pub label: String,
}

impl RunRequest {
    /// Whether the sender asked to move the chat to the picked runtime
    /// ([`SWITCH_RUNTIME_OPTION`]).
    pub fn switch_runtime(&self) -> bool {
        self.model_options
            .get(SWITCH_RUNTIME_OPTION)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// Take the switch flag out of the options (the host does, before the
    /// options are recorded or reach a harness); returns whether it was set.
    pub fn take_switch_runtime(&mut self) -> bool {
        self.model_options
            .remove(SWITCH_RUNTIME_OPTION)
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub prompt: String,
    /// The harness picked at send time. Rides the command plane so
    /// claim-on-first-command (chat row still in flight on the registry
    /// channel) dispatches — and records — the picked harness instead of the
    /// engine default. Additive + serde-defaulted for wire compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    /// Harness-specific option selections (option id -> choice id), JSON round-tripped.
    #[serde(default)]
    pub model_options: serde_json::Map<String, serde_json::Value>,
    pub cwd: String,
    pub sandbox: SandboxLevel,
    #[serde(default)]
    pub auto_approve: bool,
    /// Harness-native session id to resume, if any.
    pub resume: Option<String>,
    /// Absolute paths of attachments (images or any other file) already
    /// staged on the run device (composer uploads: UploadChunk/UploadCommit →
    /// durable path). The same paths also ride the prompt text as the
    /// [`crate::attachment_refs`] trailer (zeron's `withAttachments` transport
    /// — that's what persists in the doc); this field additionally lets a
    /// harness inline image bytes as image content blocks. Additive +
    /// serde-defaulted for wire compat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Pending attachment descriptors queued BEFORE their bytes arrive: the
    /// composer queues the Run first (durable — a lost frame can't wedge the
    /// send), then streams the bytes and seals each upload against this chat.
    /// The HOST holds the Run at WaitForAttachments until every upload id is
    /// sealed in the doc's `sealedAttachments` map, then resolves this into
    /// [`Self::attachments`] with the final paths and runs. Pending ids never
    /// enter the transcript. Additive + serde-defaulted for wire compat — old
    /// JSON without the field parses (and old hosts ignore it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_attachments: Vec<PendingAttachment>,
    /// Host-side isolated-worktree creation (see [`WorktreeSpec`]): when set,
    /// the HOST materializes the worktree at command-drain time and runs there
    /// instead of `cwd`. Additive + serde-defaulted for wire compat — an old
    /// host ignores it and runs in `cwd` (the repo's main checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeSpec>,
}

/// One attachment the composer intends to upload for a queued Run, referenced
/// by the upload id the bytes will be committed under. The descriptor is what
/// rides the durable command (never the bytes); the host matches it against
/// the doc's sealed-attachments map before executing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAttachment {
    /// The upload id the composer will `UploadCommit` under (and the host
    /// seals against the chat).
    pub upload_id: String,
    /// Display file name (persisted beside the sealed path).
    pub file_name: String,
}

/// Isolated-worktree directive riding [`RunRequest`]. The worktree is created
/// by the HOST while draining the queued Run — not by the sender over a
/// blocking `CreateWorktree` RPC — so the send path stays durable: a lost
/// relay frame can't wedge the composer on "Sending…" while the session runs
/// anyway. A request for a new worktree must either produce that worktree or
/// the command is Rejected — it never silently runs in the base checkout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSpec {
    /// The repo whose worktree to create (the space's folder on the host).
    pub repo_path: String,
    /// Base ref the fresh `cypher/<name>` branch is created off.
    pub base_ref: String,
    /// Optional human-readable name hint for the worktree folder; the stable
    /// chat key still determines reuse (a retry never mints a second
    /// worktree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_hint: Option<String>,
}

/// The session-scoped singleton id for the live plan/todo chip. Plan updates
/// carry no wire id; harnesses emit every update under this one id so
/// the fold refreshes the same chip in place. Consumers that de-duplicate
/// tool ids across segment boundaries (the engine's stale-echo filter) must
/// EXEMPT this id — it legitimately reappears in every segment for the whole
/// life of a run.
pub const LIVE_PLAN_TOOL_ID: &str = "acp-plan";

/// A decoded tool invocation, reduced to the fields each kind renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolCall {
    Exec {
        command: String,
    },
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        /// Full content; STRIPPED by the render-parts policy before entering the doc.
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },
    EditFile {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        old_string: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        new_string: Option<String>,
    },
    ApplyPatch {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Search {
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Glob {
        pattern: String,
    },
    WebFetch {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    WebSearch {
        query: String,
    },
    Todo {
        #[serde(default)]
        items: Vec<TodoItem>,
    },
    Mcp {
        server: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
    Unknown {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
}

/// A slash command advertised by the agent: typed as
/// `/name` at the start of the composer, sent to the agent as prompt text.
///
/// The fields after `input_hint` come from the engine's command table
/// (docs/design/commands.md §2.4, `protocol/vectors/commands-v1.json`) and
/// are only filled in a `ListCommands {table: 1}` reply. Every one is
/// optional and skipped when empty, so a shipped client (desktop 0.4.10,
/// iOS build 51), which decodes the first three fields only, reads the same
/// row it always did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Placeholder hint for the command's argument, when it takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
    /// Whose command it is; `None` in a legacy (harness-only) list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<CommandKind>,
    /// Why the chat's runtime can't run it (class 3): shown greyed with this
    /// reason; choosing it sends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// The named choices typed after the command (`on`, `off`, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<CommandChoice>,
    /// The menu group it is listed under (`conversation`, `agentModes`,
    /// `subagents`, `skills`, `yours`, `other`, `settingsShortcuts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// A glyph key both clients map (`flag`, `bolt`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Which fact of the chat the row's badge shows (`goal`, `fast`,
    /// `scripts`, `orchestrate`, `explain`, `context`, `subagents`,
    /// `permission`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    /// Listed with nothing typed until the owner turns it off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown_by_default: bool,
    /// Where it runs (`engine`, `shared`, `client`, `pi:…`, `claude:…`);
    /// informational.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// A custom command of one project (docs/design/commands.md §5.3):
    /// listed in that project's chats only, where it shadows the owner's
    /// own row of the same name. `None` for every other row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
}

/// Whose command a [`SlashCommand`] row is (docs/design/commands.md §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandKind {
    /// Class 1: Cypher's own, one behaviour on every runtime.
    Cypher,
    /// Class 2: one Cypher name, each runtime's own implementation.
    Runtime,
    /// The owner's custom command (§5).
    Custom,
    /// A runtime's own command outside the table (§2.3): hidden unless the
    /// owner turns it on.
    Private,
    /// A kind a later host sends.
    #[serde(other)]
    Unknown,
}

/// One named choice of a command (`/orchestrate on`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandChoice {
    pub value: String,
    /// Shown instead of `value` when set (a permission level's name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub description: String,
    /// More text follows the choice (`/goal edit <objective>`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_text: bool,
}

/// How a subagent run was launched (pi `cypher.subagents.v1` status protocol,
/// `extensions/subagents`). `Sync` = the parent tool call waited for the
/// result; `Async` = background launch (the parent tool call is just a launch
/// ack); `Message` = subagent-to-subagent message activity with no parent
/// tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubagentRunMode {
    Sync,
    Async,
    Message,
}

/// Lifecycle status of one subagent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubagentRunStatus {
    Running,
    Done,
    Error,
}

/// One subagent run's live status snapshot (pi `cypher.subagents.v1`).
///
/// Published by the pi extension's status publisher (bounded: ≤32 runs, task
/// ≤500 chars, progress tail ≤8 lines/4KiB, whole snapshot ≤64KiB); parsed by
/// the native pi harness and projected onto the chat's [`Session`] by the
/// engine. Transient run state — it is never transcript content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentRun {
    /// Extension-local run id (uuid); stable for the life of the run.
    pub run_id: String,
    /// The doc tool part id this run answers to (sync/async parent tool call).
    /// Absent for subagent-to-subagent message activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Subagent name.
    pub agent: String,
    /// Actual model in use (`None` until the child reports one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Task text (≤500 chars at the publisher; readers cap defensively).
    pub task: String,
    pub mode: SubagentRunMode,
    pub status: SubagentRunStatus,
    /// Live progress tail (≤8 lines/4KiB at the publisher).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    /// Epoch millis.
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// The Cypher child chat id backing this run, when the engine hosts it
    /// (`StartSubagent` bridge): the Inspector row becomes clickable and
    /// navigation selects the child's real live session. Additive + serde
    /// defaulted so older publishers/writers keep working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_chat_id: Option<String>,
}

/// A file modification carried inline on a tool result. Only the retired ACP
/// harnesses wrote these; older transcripts still carry them. `old_text: None`
/// means a new file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    pub new_text: String,
}

/// The model that answered one assistant message, as the harness reported it
/// (pi `message_end`: the provider's `responseModel`, else `model`).
/// `requested` is the model the harness asked for, present only when the
/// provider reported a different spelling — a relay substituting a model, a
/// CLI falling back, or just a dated snapshot of the same model (see
/// [`AnsweredModel::substituted`]).
/// One assistant message's token use (pi-goal `README` "Token budgets":
/// `totalTokens`, else input + output + cache reads + cache writes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageUsage {
    pub total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnsweredModel {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    /// The answering model's display name ("Gemini 4 Hydrogen"), recorded
    /// beside its id when the host's catalogue names it (round 7, A12).
    /// Clients show it in the message strip and fall back to `model`;
    /// older docs and clients carry none and ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl AnsweredModel {
    /// What the message strip names this model by: its display name, else
    /// its id.
    pub fn shown(&self) -> &str {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(&self.model)
    }

    /// Whether a different model answered than the one requested. Spellings
    /// of the same model don't count: a dated snapshot
    /// (`gpt-5-2026-09-01`, `claude-opus-5-20261001`, `…@20261001`), a
    /// context-window variant (`[1m]`), a provider prefix (`anthropic/…`)
    /// and case.
    pub fn substituted(&self) -> bool {
        self.requested
            .as_deref()
            .is_some_and(|requested| model_family(requested) != model_family(&self.model))
    }
}

/// A model id without the decorations that name the same model.
fn model_family(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    let mut id = id.rsplit('/').next().unwrap_or_default();
    if id.ends_with(']')
        && let Some(open) = id.rfind('[')
    {
        id = &id[..open];
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // `-20261001` / `@20261001`
    if let Some(at) = id.rfind(['-', '@'])
        && id.len() - at - 1 == 8
        && digits(&id[at + 1..])
    {
        id = &id[..at];
    }
    // `-2026-10-01`
    if id.len() > 11 && id.is_char_boundary(id.len() - 11) {
        let (head, date) = id.split_at(id.len() - 11);
        let b = date.as_bytes();
        if b[0] == b'-'
            && b[5] == b'-'
            && b[8] == b'-'
            && digits(&date[1..5])
            && digits(&date[6..8])
            && digits(&date[9..])
        {
            id = head;
        }
    }
    id.strip_suffix("-latest").unwrap_or(id).to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<String>,
    #[serde(default)]
    pub multi_select: bool,
    /// Set when this is a permission prompt rather than a question the agent
    /// asks: clients show it as an approval and file it under the tool call
    /// it gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionPrompt>,
    /// The subagent that asked, when the question was forwarded from one of
    /// the chat's child chats rather than asked by the chat's own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by: Option<String>,
}

/// `ask_user`'s "write your own answer" option (`FREEFORM_SENTINEL` in
/// pi-runtime/tools/ask-user.ts, on both runtimes): picking it asks the
/// next stage for typed text. A client shows it as its own way to write an
/// answer, never as a button with this text; it is never the owner's
/// answer itself. The rule is `protocol/vectors/ask-user-options-v1.json`,
/// run by every reader (docs/design/commands.md §14.1).
pub const ASK_USER_FREEFORM_OPTION: &str = "\u{270f}\u{fe0f} Type custom response...";

/// Whether an option label is `ask_user`'s freeform sentinel
/// ([`ASK_USER_FREEFORM_OPTION`]), as a question lists or an answer echoes it.
pub fn is_freeform_option(label: &str) -> bool {
    label.trim() == ASK_USER_FREEFORM_OPTION
}

impl UserInputQuestion {
    /// The options a person picks from: the listed ones without the
    /// freeform sentinel.
    pub fn choices(&self) -> impl Iterator<Item = &str> {
        self.options
            .iter()
            .map(String::as_str)
            .filter(|label| !is_freeform_option(label))
    }

    /// Whether the question also takes a typed answer through the sentinel.
    pub fn offers_freeform(&self) -> bool {
        self.options.iter().any(|label| is_freeform_option(label))
    }
}

/// What a permission prompt is about (Cypher's Pi permission extension).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionPrompt {
    pub kind: PermissionPromptKind,
    /// The tool call waiting on the answer, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// What clients show above the unchanged buttons (docs/design/permission-card.md),
    /// built by the policy (`pi-runtime/policy/card.ts`). `None` from a Runtime before
    /// the card, and for a card that doesn't decode: it never costs the prompt its kind,
    /// its call or the question (clients then parse the question as before).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_card"
    )]
    pub card: Option<PermissionCard>,
}

/// A permission card that fails to decode reads as no card (design §2, "lenient
/// decoding"): the rest of the prompt still decodes.
fn lenient_card<'de, D>(deserializer: D) -> Result<Option<PermissionCard>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// The permission card (docs/design/permission-card.md §3; vectors
/// `protocol/vectors/permission-card-v1.json`). `text` is all a client renders:
/// `text[lang]`, else `text.en`. The other fields are data for tests, the plan
/// coordinator and accessibility; no client rebuilds a sentence from them.
/// Strings rather than enums, so an older client reads a newer category or mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionCard {
    pub version: u32,
    /// `en` or `zh`: the language the owner writes in.
    pub lang: String,
    /// What kind of risk it is (`leaves-machine`, `deletes-outside`, …).
    pub category: String,
    /// The floor row that holds it, when one does: it is never approved
    /// automatically (the card's only warning tone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<String>,
    /// How the reviewing model took part: `asked`, `unavailable`, `paused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    /// Why no reviewing model decided, for `unavailable`: `none`, `auth`,
    /// `timeout`, `error`, `unreadable` (the card's required line says it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_cause: Option<String>,
    /// The concern the reviewing model asked with (its closed list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concern: Option<String>,
    pub text: CardTexts,
    #[serde(default)]
    pub targets: Vec<CardTarget>,
    pub details: CardDetails,
    /// What the agent said it is for, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<CardOwner>,
    /// The reviewing model's reason, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lasting: Option<CardLasting>,
}

impl PermissionCard {
    /// The text a client shows: in the card's language, else English.
    pub fn shown_text(&self) -> &CardText {
        match (self.lang.as_str(), &self.text.zh) {
            ("zh", Some(zh)) => zh,
            _ => &self.text.en,
        }
    }

    /// The title as plain text (code spans as written, no markup).
    pub fn title_text(&self, english: bool) -> String {
        let text = if english {
            &self.text.en
        } else {
            self.shown_text()
        };
        text.title
            .iter()
            .map(|segment| segment.text.as_str())
            .collect()
    }

    /// The card's tone: a floor row holds it, or not. The one rule behind
    /// the card header's icon and the Needs you item's glyph
    /// ([`SessionAsk::tone`](crate::SessionAsk::tone)); iOS reads the same
    /// rule, both pinned by the vectors' `tone`.
    pub fn tone(&self) -> PermissionTone {
        if self.floor.is_some() {
            PermissionTone::Warning
        } else {
            PermissionTone::Neutral
        }
    }

    /// Name the subagent that asked in the card's "Requested by" field: the
    /// engine does this once, where it forwards a child chat's request into
    /// the chat the owner looks at, so every client shows it and no header
    /// needs it (docs/development/permission-card-3b.md). The field is the
    /// first row of the formal layout (`heading` set; it opens with its label
    /// segment); the agent's name goes ahead of what the host said
    /// (`actor · Pi · <model>`), in every language the card carries. An
    /// earlier card (no heading) has no such field and is left as it is.
    /// Idempotent.
    pub fn name_requester(&mut self, agent: &str) {
        let agent = agent.trim();
        if agent.is_empty() {
            return;
        }
        let named = format!("{agent} · ");
        for text in std::iter::once(&mut self.text.en).chain(self.text.zh.as_mut()) {
            if text.heading.is_none() {
                continue;
            }
            let Some(row) = text.relation.first_mut() else {
                continue;
            };
            if !row.first().is_some_and(|segment| segment.label) {
                continue;
            }
            if row
                .get(1)
                .is_some_and(|segment| !segment.label && segment.text.starts_with(&named))
            {
                continue;
            }
            row.insert(
                1,
                CardSegment {
                    text: named.clone(),
                    code: false,
                    label: false,
                    mark: None,
                },
            );
        }
    }
}

impl PermissionPrompt {
    /// The prompt's tone ([`PermissionCard::tone`]); a prompt without a card
    /// (an earlier Runtime) is neutral.
    pub fn tone(&self) -> PermissionTone {
        self.card
            .as_ref()
            .map_or(PermissionTone::Neutral, PermissionCard::tone)
    }
}

/// A permission request's tone (docs/development/permission-card-3.md): an
/// ordinary request, or a floor case the policy never approves on its own.
/// Clients show it only as an icon in neutral ink — a shield or a warning
/// triangle — on the card's header and on the Needs you item for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionTone {
    #[default]
    Neutral,
    Warning,
}

impl PermissionTone {
    /// Its name on the wire and in the vectors (`neutral`, `warning`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Warning => "warning",
        }
    }
}

/// A tone that doesn't decode (a newer engine's) reads as none: the rest of
/// the row still decodes.
pub(crate) fn lenient_tone<'de, D>(deserializer: D) -> Result<Option<PermissionTone>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardTexts {
    pub en: CardText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zh: Option<CardText>,
}

/// One language's sections (docs/development/permission-card-2.md). A
/// Runtime with the formal layout sends `heading`: then `relation` holds the
/// fixed fields (each row opens with its label segment), `why` the
/// "Approval required" line, `fold` the Details title over `details.body`
/// (under `body_label`) and the `more` rows. Without `heading` (an older
/// Runtime) the same keys are the earlier paragraphs, shown in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardText {
    /// The category's label.
    pub risk: String,
    pub title: Vec<CardSegment>,
    pub why: Vec<CardSegment>,
    #[serde(default)]
    pub relation: Vec<Vec<CardSegment>>,
    pub fold: Vec<CardSegment>,
    /// "Permission request": present in the formal layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    /// The label over the details body ("Command", "Path", "Input").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_label: Option<String>,
    /// Rows inside the fold after the body, each opening with its label.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<Vec<CardSegment>>,
}

/// A run of text: plain, code (`code`), a muted label (`label`), or a marked
/// target in the details (`mark`: `sensitive`, `outside-host`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardSegment {
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub code: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub label: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardTarget {
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
}

/// The command, paths or input as the request has them, marked; a write's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardDetails {
    pub body: Vec<CardSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

/// The owner's words the card quotes, and how they relate to the request
/// (`covered`, `not-mentioned`, `unknown`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardOwner {
    pub quote: String,
    pub source: String,
    #[serde(rename = "match")]
    pub matches: String,
}

/// What the broadest kept option would allow: the button's label, its scope
/// (`project`, `task`, `chat`, `always`) and the patterns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardLasting {
    pub option: String,
    pub scope: String,
    #[serde(default)]
    pub patterns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionPromptKind {
    /// Run a command outside the sandbox.
    Escalate,
    /// A file tool reaching past the defaults.
    Access,
    /// A domain the filtered network does not allow yet.
    Network,
    /// An MCP or extension tool set to ask.
    Tool,
}

/// How permission control treated one tool call, for the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolPermission {
    pub outcome: PermissionOutcome,
    /// How long the approval behind `outside` or `allowed` lasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PermissionScope>,
    /// The command rule that let it run outside, as people read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// What the agent said the command was for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionOutcome {
    /// Ran outside the sandbox.
    Outside,
    /// Ran in the sandbox, which withheld something it needed.
    Blocked,
    /// The user or a rule refused it; it did not run.
    Denied,
    /// A file tool's access was approved.
    Allowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionScope {
    Once,
    Chat,
    Always,
    /// An existing grant or rule; nobody was asked.
    Rule,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputAnswer {
    pub question_id: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DoneStatus {
    Completed,
    Interrupted,
    Errored,
}

/// The normalized streaming event every harness emits.
///
/// Mirrors zeron's `AgentEvent` tagged enum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AgentEvent {
    #[serde(rename_all = "camelCase")]
    SessionStarted {
        harness: HarnessId,
        model: String,
        #[serde(default)]
        tools: Vec<String>,
        cwd: String,
        /// Harness-native session id (used for resume).
        session_id: String,
        assistant_message_id: String,
    },
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    /// Backend-internal steering boundary marker.
    #[serde(rename_all = "camelCase")]
    AssistantMessageCompleted {
        assistant_message_id: String,
        /// The model that answered this message, when the harness knows it
        /// (pi). The engine records it on the segment's doc entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<AnsweredModel>,
        /// The message's token use, when the harness reports it (a goal's
        /// token budget, docs/design/commands.md §3.1). Additive: older
        /// events carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<MessageUsage>,
        /// Harness-native message identifier for this completed assistant
        /// message (e.g. Antigravity ACP `messageId` `"step-5"` on agy 1.5.28+
        /// for per-turn `session/fork`). Additive: older events carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness_message_id: Option<String>,
    },
    ToolCall {
        id: String,
        call: ToolCall,
    },
    #[serde(rename_all = "camelCase")]
    ToolResult {
        id: String,
        is_error: bool,
        /// Tool output text, capped by the emitting harness. The doc-side
        /// fold applies its own byte cap before anything persists.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        /// Inline file diff for edit-shaped tools (older ACP transcripts only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<ToolDiff>,
        /// How permission control treated the call (Pi only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<ToolPermission>,
    },
    /// Live progress for an UNRESOLVED tool (pi `tool_execution_update`): the
    /// streamed partial output while a long-running tool — a subagent, a long
    /// build — is still in flight. The journal records it; the doc fold
    /// refreshes the tool part's transient `progress` column, and resolve
    /// (`ToolResult`) clears it. Transient run state, never content: unlike
    /// `ToolResult::output` it is NOT a one-liner policy question — it is
    /// gone the moment the tool resolves.
    #[serde(rename_all = "camelCase")]
    ToolProgress {
        id: String,
        /// Partial output, already capped by the emitting harness; the doc
        /// fold tails it again before anything persists.
        output: String,
    },
    /// Render-only translation of an assistant statement, streamed. Pi keeps
    /// its original assistant message/context; Cypher applies this side-band
    /// event to the displayed transcript.
    ///
    /// Without `source` the frame rewrites the turn's LAST text part — the
    /// final answer, translated while the turn waits for it. With `source` it
    /// rewrites the text part the model wrote as `source`: a statement made
    /// alongside a tool call, translated in the background while the turn
    /// moves on, so by the time its frames land it is no longer the last one.
    ///
    /// `text` is the WHOLE replacement for the message's rendered text, not a
    /// delta and not just the translation: the publisher has already applied
    /// its own append/replace mode, so the fold assigns and a series of frames
    /// renders as streaming output. That is what makes a frame idempotent —
    /// re-sending one, or replaying the journal, converges on the same text
    /// instead of appending a second copy of the answer.
    ///
    /// Frames arrive every ~150ms while a translation runs, and at least every
    /// few seconds even when nothing changed. That keepalive is load-bearing:
    /// translation runs after the visible answer has finished streaming, and a
    /// turn whose stream falls silent is parked with everything after it
    /// dropped, which used to discard finished translations whole.
    #[serde(rename_all = "camelCase")]
    Translation {
        text: String,
        /// The statement as the model wrote it, naming the part to rewrite.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// The translation the agent received in place of a user's prompt. The
    /// transcript keeps showing the prompt as typed; the engine stamps this
    /// onto the user entry whose text is `source` as its agent version, so a
    /// quote taken from the prompt can be mapped back to the words the agent
    /// actually read. Never folded into an assistant segment and never
    /// persisted to the run journal — the stamp on the user entry is the
    /// record.
    #[serde(rename_all = "camelCase")]
    InputTranslation {
        /// The user's own words the translation replaced (the request only,
        /// never the reference context wrapped around it).
        source: String,
        text: String,
    },
    /// Kept as a harness passthrough (rate-limit probes); never persisted to docs.
    #[serde(rename_all = "camelCase")]
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    /// Live context-window occupancy (pi `get_session_stats.contextUsage`). Run-state only, like
    /// `SubagentStatus`: the engine mirrors it onto the chat's local session
    /// projection — never journaled, never folded, never a status driver.
    #[serde(rename_all = "camelCase")]
    ContextUsage {
        used: u64,
        size: u64,
    },
    /// The runtime compacted the conversation's context (Pi
    /// `compaction_end`, Claude Code's `compact_boundary`). Run-state only,
    /// like `ContextUsage`: the engine marks the goal contract stale (the
    /// next message carries it in full, docs/design/commands.md §3.7) —
    /// never journaled, never folded.
    Compacted {
        #[serde(default)]
        auto: bool,
    },
    /// The agent advertised (or changed) its slash-command set. The engine caches the latest list per
    /// harness for the composer's `/` popup; never persisted to docs.
    #[serde(rename_all = "camelCase")]
    AvailableCommands {
        commands: Vec<SlashCommand>,
    },
    Error {
        message: String,
    },
    /// An extension's `notify` (info/warning) during a model turn — a
    /// provider bridge's rate-limit warning, say. Not reply text: never
    /// folded into the transcript, never part of Done's `result`, never
    /// journaled, never sent to the model. The engine keeps the latest one
    /// on the chat's session row ([`crate::Session::notice`]); clients show
    /// it in the status strip for a while. An extension COMMAND's notify
    /// (a slash command that never starts the agent) is its output and
    /// still streams as `TextDelta`; error notifies stay `Error`.
    Notice {
        level: crate::NoticeLevel,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    InputRequested {
        request_id: String,
        questions: Vec<UserInputQuestion>,
    },
    #[serde(rename_all = "camelCase")]
    InputResolved {
        request_id: String,
        /// The user's answers, when resolved by an explicit response rather
        /// than a timeout/withdrawal (additive; absent on older records).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<Vec<UserInputAnswer>>,
    },
    #[serde(rename_all = "camelCase")]
    Steered {
        assistant_message_id: Option<String>,
        next_assistant_message_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        status: DoneStatus,
        result: Option<String>,
        error: Option<String>,
        session_id: Option<String>,
    },
    /// Live subagent status projection (pi `cypher.subagents.v1`). The engine
    /// consumes this as run-state only: it updates the chat's session
    /// projection and neither folds it into the transcript doc nor journals
    /// it (no transcript row, no workspace last-message bump, no
    /// Working/Idle transition).
    #[serde(rename_all = "camelCase")]
    SubagentStatus {
        runs: Vec<SubagentRun>,
    },
    /// Live output throughput (pi `cypher.throughput.v1`); `None` clears it.
    /// Run-state only, like `ContextUsage`: mirrored onto the chat's local
    /// session projection — never journaled, folded, or a status driver.
    #[serde(rename_all = "camelCase")]
    Throughput {
        throughput: Option<crate::Throughput>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_event_round_trips() {
        let ev = AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "cargo test".into(),
            },
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn assistant_message_completed_carries_its_model_additively() {
        let old = r#"{"type":"assistantMessageCompleted","assistantMessageId":"a1"}"#;
        assert_eq!(
            serde_json::from_str::<AgentEvent>(old).unwrap(),
            AgentEvent::AssistantMessageCompleted {
                assistant_message_id: "a1".into(),
                model: None,
                usage: None,
                harness_message_id: None,
            }
        );
        let ev = AgentEvent::AssistantMessageCompleted {
            assistant_message_id: "a1".into(),
            model: Some(AnsweredModel {
                label: None,
                model: "gpt-5.4".into(),
                requested: Some("gpt-6-astra".into()),
            }),
            usage: None,
            harness_message_id: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(
            json,
            r#"{"type":"assistantMessageCompleted","assistantMessageId":"a1","model":{"model":"gpt-5.4","requested":"gpt-6-astra"}}"#
        );
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);

        let with_harness_id = AgentEvent::AssistantMessageCompleted {
            assistant_message_id: "a2".into(),
            model: None,
            usage: None,
            harness_message_id: Some("step-5".into()),
        };
        let json2 = serde_json::to_string(&with_harness_id).unwrap();
        assert_eq!(
            json2,
            r#"{"type":"assistantMessageCompleted","assistantMessageId":"a2","harnessMessageId":"step-5"}"#
        );
        assert_eq!(
            serde_json::from_str::<AgentEvent>(&json2).unwrap(),
            with_harness_id
        );
    }

    #[test]
    fn a_spelling_of_the_requested_model_is_not_a_substitute() {
        let answered = |model: &str, requested: Option<&str>| AnsweredModel {
            label: None,
            model: model.into(),
            requested: requested.map(str::to_owned),
        };
        for (served, requested) in [
            ("gpt-6-astra-2026-09-01", "gpt-6-astra"),
            ("claude-opus-5-5-20261001", "claude-opus-5-5"),
            ("claude-opus-5-5", "claude-opus-5-5[1m]"),
            ("claude-opus-5-5@20261001", "anthropic/claude-opus-5-5"),
            ("GPT-5.4", "gpt-5.4"),
            ("grok-4.6-latest", "grok-4.6"),
        ] {
            assert!(
                !answered(served, Some(requested)).substituted(),
                "{served} answers {requested}"
            );
        }
        assert!(!answered("gpt-6-astra", None).substituted());
        for (served, requested) in [
            ("gpt-5.4-mini", "gpt-6-astra"),
            ("claude-sonnet-5-20261001", "claude-opus-5-5"),
            ("gpt-5.4", "gpt-5.4-mini"),
            ("deepseek-v4", "deepseek-v4-flash-0731"),
        ] {
            assert!(
                answered(served, Some(requested)).substituted(),
                "{served} substitutes {requested}"
            );
        }
    }

    #[test]
    fn tool_progress_round_trips_camel_case() {
        let ev = AgentEvent::ToolProgress {
            id: "t1".into(),
            output: "line\nline 2".into(),
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(
            json,
            r#"{"type":"toolProgress","id":"t1","output":"line\nline 2"}"#
        );
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn run_request_attachments_default_and_round_trip() {
        // Old-wire JSON without the field parses (additive compat)…
        let old = r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":null}"#;
        let req: RunRequest = serde_json::from_str(old).unwrap();
        assert!(req.attachments.is_empty());
        // …and an empty list serializes away (old readers never see it).
        let json = serde_json::to_value(&req).unwrap();
        assert!(json.get("attachments").is_none());
        // Populated lists round-trip.
        let req = RunRequest {
            attachments: vec!["/tmp/a.png".into()],
            pending_attachments: Vec::new(),
            ..req
        };
        let round: RunRequest =
            serde_json::from_value(serde_json::to_value(&req).unwrap()).unwrap();
        assert_eq!(round.attachments, vec!["/tmp/a.png".to_string()]);
    }

    #[test]
    fn run_request_pending_attachments_default_and_round_trip() {
        // Old-wire JSON without the field parses (additive compat)…
        let old = r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":null}"#;
        let req: RunRequest = serde_json::from_str(old).unwrap();
        assert!(req.pending_attachments.is_empty());
        // …and an empty list serializes away (old readers never see it).
        let json = serde_json::to_value(&req).unwrap();
        assert!(json.get("pendingAttachments").is_none());
        // Populated descriptors round-trip camelCased.
        let req = RunRequest {
            pending_attachments: vec![PendingAttachment {
                upload_id: "up-1".into(),
                file_name: "photo.png".into(),
            }],
            ..req
        };
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(
            value["pendingAttachments"],
            serde_json::json!([{ "uploadId": "up-1", "fileName": "photo.png" }])
        );
        let round: RunRequest = serde_json::from_value(value).unwrap();
        assert_eq!(round.pending_attachments[0].upload_id, "up-1");
        assert_eq!(round.pending_attachments[0].file_name, "photo.png");
        // Coexists with the final-path field (seal resolution target).
        let old = r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":null,"attachments":["/x/a.png"],"pendingAttachments":[{"uploadId":"up-2","fileName":"b.png"}]}"#;
        let req: RunRequest = serde_json::from_str(old).unwrap();
        assert_eq!(req.attachments, vec!["/x/a.png".to_string()]);
        assert_eq!(req.pending_attachments.len(), 1);
    }

    #[test]
    fn run_request_worktree_default_and_round_trip() {
        // Old-wire JSON without the field parses (additive compat)…
        let old = r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":null}"#;
        let req: RunRequest = serde_json::from_str(old).unwrap();
        assert!(req.worktree.is_none());
        // …and `None` serializes away (old readers never see it).
        let json = serde_json::to_value(&req).unwrap();
        assert!(json.get("worktree").is_none());
        // A populated spec round-trips camelCased.
        let req = RunRequest {
            worktree: Some(WorktreeSpec {
                repo_path: "/repos/comet".into(),
                base_ref: "main".into(),
                name_hint: Some("my-feature".into()),
            }),
            ..req
        };
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(
            value["worktree"],
            serde_json::json!({
                "repoPath": "/repos/comet",
                "baseRef": "main",
                "nameHint": "my-feature",
            })
        );
        let round: RunRequest = serde_json::from_value(value).unwrap();
        assert_eq!(
            round.worktree,
            Some(WorktreeSpec {
                repo_path: "/repos/comet".into(),
                base_ref: "main".into(),
                name_hint: Some("my-feature".into()),
            })
        );
        // Missing optionals (nameHint) parse fine.
        let bare = serde_json::json!({
            "prompt": "p",
            "cwd": ".",
            "sandbox": "workspace-write",
            "worktree": { "repoPath": "/r", "baseRef": "main" },
        });
        let parsed: RunRequest = serde_json::from_value(bare).unwrap();
        assert_eq!(
            parsed.worktree,
            Some(WorktreeSpec {
                repo_path: "/r".into(),
                base_ref: "main".into(),
                name_hint: None,
            })
        );
    }

    #[test]
    fn harness_id_uses_kebab_case() {
        assert_eq!(
            serde_json::to_string(&HarnessId::ClaudeCode).unwrap(),
            "\"claude-code\""
        );
    }

    #[test]
    fn subagent_status_event_round_trips_camel_case() {
        let ev = AgentEvent::SubagentStatus {
            runs: vec![
                SubagentRun {
                    run_id: "run-1".into(),
                    tool_call_id: Some("t1".into()),
                    agent: "planner".into(),
                    model: Some("anthropic/claude-sonnet-4".into()),
                    task: "Plan the panel".into(),
                    mode: SubagentRunMode::Async,
                    status: SubagentRunStatus::Running,
                    progress: Some("line 1\nline 2".into()),
                    started_at: 1000,
                    updated_at: 2000,
                    ended_at: None,
                    child_chat_id: Some("child-1".into()),
                },
                SubagentRun {
                    run_id: "run-2".into(),
                    tool_call_id: None,
                    agent: "reviewer".into(),
                    model: None,
                    task: "Review the diff".into(),
                    mode: SubagentRunMode::Message,
                    status: SubagentRunStatus::Done,
                    progress: None,
                    started_at: 3000,
                    updated_at: 4000,
                    ended_at: Some(4000),
                    child_chat_id: None,
                },
            ],
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(
            json,
            r#"{"type":"subagentStatus","runs":[{"runId":"run-1","toolCallId":"t1","agent":"planner","model":"anthropic/claude-sonnet-4","task":"Plan the panel","mode":"async","status":"running","progress":"line 1\nline 2","startedAt":1000,"updatedAt":2000,"childChatId":"child-1"},{"runId":"run-2","agent":"reviewer","task":"Review the diff","mode":"message","status":"done","startedAt":3000,"updatedAt":4000,"endedAt":4000}]}"#
        );
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
        // Optional fields (toolCallId/model/progress/endedAt) omit cleanly.
        let bare = serde_json::json!({ "type": "subagentStatus", "runs": [] });
        let parsed: AgentEvent = serde_json::from_value(bare).unwrap();
        assert_eq!(parsed, AgentEvent::SubagentStatus { runs: vec![] });
    }

    #[test]
    fn subagent_run_enums_use_camel_case() {
        assert_eq!(
            serde_json::to_string(&SubagentRunMode::Sync).unwrap(),
            "\"sync\""
        );
        assert_eq!(
            serde_json::to_string(&SubagentRunStatus::Error).unwrap(),
            "\"error\""
        );
    }
}
