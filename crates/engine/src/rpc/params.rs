//! Request parameter shapes for the engine RPC surface.

use serde::Deserialize;

use cypher_doc::SessionCommandPayload;
use cypher_proto::agent_prompt::AgentQuote;
use cypher_proto::{
    ChatConfig, HarnessId, RunRequest, SideChatSource, SubagentRunMode, UserInputAnswer,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChatParams {
    pub(super) chat_id: String,
}

/// `WatchPlanBody`: a work item's entry in its workspace chat's doc.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlanBodyParams {
    pub(super) chat_id: String,
    pub(super) work_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListModelsParams {
    pub(super) harness: HarnessId,
}

/// `ListCommands` (docs/design/commands.md §2.4): `table: 1` asks for the
/// whole command table of the chat's runtime; without it (every shipped
/// client) the reply is the harness's own list, as before.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListCommandsParams {
    pub(super) harness: HarnessId,
    #[serde(default)]
    pub(super) chat_id: Option<String>,
    #[serde(default)]
    pub(super) table: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PiSessionModesParams {
    #[serde(default)]
    pub(super) chat_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetChatFastModeParams {
    pub(super) chat_id: String,
    pub(super) enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DetectPiLanguageParams {
    pub(super) text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetHarnessEnabledParams {
    pub(super) harness: HarnessId,
    pub(super) enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PiPackageParams {
    pub(super) source: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QueueCommandParams {
    pub(super) chat_id: String,
    pub(super) command: SessionCommandPayload,
}

/// `RetryCommand` and `DismissCommand`: one command of one chat.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RetryCommandParams {
    pub(super) chat_id: String,
    pub(super) command_id: String,
}

/// `FailUploads`: the uploads a queue-first Run will never get.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FailUploadsParams {
    pub(super) chat_id: String,
    pub(super) upload_ids: Vec<String>,
    #[serde(default)]
    pub(super) dismiss_message_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepoPathParams {
    /// `repoPath` per §3.5 (the §2.1 shorthand `repo` is accepted as an alias).
    #[serde(alias = "repo")]
    pub(super) repo_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SwitchRefParams {
    /// The checkout to switch — a session's cwd (main folder or worktree).
    pub(super) repo_path: String,
    pub(super) ref_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreateWorktreeParams {
    #[serde(alias = "repo")]
    pub(super) repo_path: String,
    pub(super) branch: String,
    /// The new branch's name; a generated one when absent (older callers).
    #[serde(default)]
    pub(super) new_branch: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeleteWorktreeParams {
    #[serde(alias = "repo")]
    pub(super) repo_path: String,
    #[serde(alias = "path")]
    pub(super) worktree_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListFoldersParams {
    #[serde(default)]
    pub(super) path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileSearchParams {
    pub(super) query: String,
    #[serde(default)]
    pub(super) chat_id: Option<String>,
    #[serde(default)]
    pub(super) space_id: Option<String>,
    /// Existing linked worktree selected for a new chat. The engine accepts it
    /// only after verifying it against the space repository's worktree list.
    #[serde(default)]
    pub(super) path: Option<String>,
    /// With `chatId`: search a project the chat's workspace grants instead of
    /// the chat's own folder (see [`WorkspaceFileParams::root_space_id`]).
    #[serde(default)]
    pub(super) root_space_id: Option<String>,
    /// Rejected on search RPCs (read-only folder grants allow file reads only).
    #[serde(default)]
    pub(super) root_grant_id: Option<String>,
}

/// `GrantChatReadRoot`: persist a session-scoped read-only directory grant on
/// the chat's host device for the target directory (or the file's parent).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GrantChatReadRootParams {
    pub(super) chat_id: String,
    pub(super) path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkspaceFileParams {
    pub(super) chat_id: String,
    /// Optimistic context check: never silently read a newly switched checkout.
    pub(super) cwd: String,
    /// A workspace's own chat only: address the folder of this project (a
    /// space its scope grants, on the workspace's host device) instead of the
    /// chat's own folder. Absent: the chat's own folder, as before.
    #[serde(default)]
    pub(super) root_space_id: Option<String>,
    /// Session-scoped read-only grant id (from `GrantChatReadRoot`). Accepted
    /// only by `ReadWorkspaceFile` and `ReadWorkspaceFileChunk`, and mutually
    /// exclusive with `rootSpaceId`.
    #[serde(default)]
    pub(super) root_grant_id: Option<String>,
    #[serde(default)]
    pub(super) path: String,
    /// `WriteWorkspaceFile` only: the full replacement text.
    #[serde(default)]
    pub(super) text: Option<String>,
    /// Move/copy destination (relative, like `path`).
    #[serde(default)]
    pub(super) to: Option<String>,
    /// `CreateWorkspaceEntry`: a folder rather than an empty file.
    #[serde(default)]
    pub(super) directory: bool,
    /// Chunked reads/writes: the byte offset of this slice.
    #[serde(default)]
    pub(super) offset: u64,
    /// `WriteWorkspaceFileChunk`: the slice, base64.
    #[serde(default)]
    pub(super) data: Option<String>,
    /// `DeleteWorkspaceEntry`: remove for good instead of the Trash.
    #[serde(default)]
    pub(super) permanent: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpenTerminalParams {
    pub(super) chat_id: String,
    pub(super) cols: u16,
    pub(super) rows: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TerminalIdParams {
    pub(super) terminal_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubscribeTerminalParams {
    pub(super) terminal_id: String,
    #[serde(default)]
    pub(super) after_seq: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WriteTerminalParams {
    pub(super) terminal_id: String,
    /// Base64 input bytes (plain UTF-8 accepted leniently).
    pub(super) data: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResizeTerminalParams {
    pub(super) terminal_id: String,
    pub(super) cols: u16,
    pub(super) rows: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UploadChunkParams {
    pub(super) upload_id: String,
    /// Base64 payload chunk.
    pub(super) data: String,
    #[serde(default)]
    pub(super) seq: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UploadCommitParams {
    pub(super) upload_id: String,
    pub(super) file_name: String,
    /// Chat to seal the committed attachment against (queue-first sends: the
    /// host records the durable final path so a waiting Run can execute).
    /// Additive + defaulted — old clients commit without sealing.
    #[serde(default)]
    pub(super) chat_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReadAttachmentChunkParams {
    pub(super) path: String,
    #[serde(default)]
    pub(super) offset: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FetchToolBlobParams {
    /// Doc-resident sidecar ref (`{chatId}/{partId}` or `…​.diff`).
    pub(super) blob_ref: String,
}

/// `StartSubagent` params — the Cypher bridge's bounded start request. All
/// string fields are length-checked at the handler (see the bounds below) so
/// a misbehaving publisher can never mint an unbounded persisted row.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StartSubagentParams {
    pub(super) parent_chat_id: String,
    /// Parent `cypher.subagents.v1` run id — the idempotence key with
    /// `parent_chat_id`.
    pub(super) run_id: String,
    pub(super) agent: String,
    /// Short task label for the child row (title / Inspector); ≤500 chars.
    pub(super) task: String,
    /// The FULL task text for the initial run when it outgrows `task` (the
    /// extension accepts tasks up to 64 KiB). Absent: `task` is the prompt.
    #[serde(default)]
    pub(super) prompt: Option<String>,
    pub(super) mode: SubagentRunMode,
    /// Parent tool call id this run answers to (sync/async); persisted on the
    /// child row as the durable link to the parent's transcript part.
    #[serde(default)]
    pub(super) tool_call_id: Option<String>,
    /// Optional cwd override; defaults to the parent's cwd.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// Persisted child agent profile (reapplied on later child turns).
    pub(super) system_prompt: String,
    #[serde(default)]
    pub(super) tools: Vec<String>,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) thinking: Option<String>,
    /// Messaging-channel root (the parent extension's `messageRoot`).
    pub(super) message_root: String,
    #[serde(default)]
    pub(super) child_index: u32,
    /// Messaging address of this run when it is not the agent name; host-local
    /// like the channel it names, so it is never written to the synced row.
    #[serde(default)]
    pub(super) address: Option<String>,
    /// A read-only profile (or call): the child's bash runs in a read-only
    /// sandbox (`ChildAgentProfile::read_only`). Absent from older Runtimes: false.
    #[serde(default)]
    pub(super) read_only: bool,
}

/// `SavePiSubagent` params: the edited profile, plus the name the editor was
/// opened on so a rename can retire the old file. Absent `originalName` means
/// "create", which refuses to overwrite an existing profile.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SavePiSubagentParams {
    #[serde(flatten)]
    pub(super) agent: crate::pi::subagents::PiSubagent,
    #[serde(default)]
    pub(super) original_name: Option<String>,
}

/// `DeletePiSubagent` params.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeletePiSubagentParams {
    pub(super) name: String,
}

/// The Mutate surface (DataRpc), tagged by `op`.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(super) enum MutateParams {
    #[serde(rename_all = "camelCase")]
    CreateChat {
        chat_id: String,
        /// The project the chat is created in — fixes host device + base cwd.
        /// `None` mints a project-less chat: `deviceId` picks the host and the
        /// cwd defaults to `~` (expanded on the host at run time).
        #[serde(default)]
        space_id: Option<String>,
        /// Host device for a project-less chat; ignored when `spaceId` is set.
        #[serde(default)]
        device_id: Option<String>,
        #[serde(default)]
        config: Option<ChatConfig>,
        /// The picked ref, named on the row from the first frame (the footer
        /// read "Select ref" until the diff reconciler stamped it).
        #[serde(default)]
        branch: Option<String>,
        /// Cwd override (isolated-worktree path); default = the space's folder.
        #[serde(default)]
        cwd: Option<String>,
        /// End-to-end encrypt this chat (`true`) or not (`false`); absent:
        /// the account's default (docs/design/e2e-chats.md §3.10, §11).
        #[serde(default)]
        encrypted: Option<bool>,
    },
    /// Create a space (device + folder pair). Idempotent by id; a live
    /// duplicate `(deviceId, path)` no-ops. `gitDetected` is seeded from the
    /// picker's FolderEntry — the owning device's SpacesSync re-verifies.
    #[serde(rename_all = "camelCase")]
    CreateSpace {
        space_id: String,
        device_id: String,
        path: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        git_detected: bool,
    },
    /// LWW display-name set; `name: None` clears back to basename(path).
    #[serde(rename_all = "camelCase")]
    RenameSpace {
        space_id: String,
        #[serde(default)]
        name: Option<String>,
    },
    /// Hard delete: cascades to every chat (and session row) in the space.
    /// Live runs hosted here are interrupted best-effort.
    #[serde(rename_all = "camelCase")]
    DeleteSpace { space_id: String },
    #[serde(rename_all = "camelCase")]
    RenameChat { chat_id: String, title: String },
    /// Set the chat's checkout branch label — the sidebar's
    /// "project · branch" sub-line.
    #[serde(rename_all = "camelCase")]
    SetChatBranch { chat_id: String, branch: String },
    /// Retarget a chat onto another folder — mid-session switch to an
    /// EXISTING worktree (the picked ref's checkout). Next run starts a
    /// fresh harness conversation there (resume is cwd-scoped).
    #[serde(rename_all = "camelCase")]
    SetChatCwd { chat_id: String, cwd: String },
    /// Backdate a chat's activity timestamps (epoch ms) — the sidebar's
    /// relative-time column. Used by tooling/seeds; the doc fold sets these on
    /// real message traffic.
    #[serde(rename_all = "camelCase")]
    SetChatActivity {
        chat_id: String,
        #[serde(default)]
        last_message_at: Option<i64>,
        #[serde(default)]
        created_at: Option<i64>,
    },
    /// Re-home a chat to another device (tooling/seeds; device migration later).
    #[serde(rename_all = "camelCase")]
    SetChatHost { chat_id: String, device_id: String },
    #[serde(rename_all = "camelCase")]
    SetChatArchived { chat_id: String, archived: bool },
    /// User pins (synced LWW): pinned projects lead the sidebar, pinned
    /// sessions lead their project's list.
    #[serde(rename_all = "camelCase")]
    SetChatPinned { chat_id: String, pinned: bool },
    /// "Encrypt this chat" (docs/design/e2e-chats.md §9.3 step 1): any
    /// device writes the request; the chat's host converts it (step 5 of the
    /// plan builds the conversion).
    #[serde(rename_all = "camelCase")]
    EncryptChat { chat_id: String },
    #[serde(rename_all = "camelCase")]
    CancelEncryptChat { chat_id: String },
    #[serde(rename_all = "camelCase")]
    SetSpacePinned { space_id: String, pinned: bool },
    /// Sidebar glyph + colour keys for a project (synced LWW; absent/null
    /// clears to the default).
    #[serde(rename_all = "camelCase")]
    SetSpaceAppearance {
        space_id: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        color: Option<String>,
    },
    /// Full-config replace on the chat row (zeron `SetChatConfig`): the
    /// composer's mid-session model / reasoning / options changes, LWW-synced
    /// so they survive restarts and reach every device.
    #[serde(rename_all = "camelCase")]
    SetChatConfig { chat_id: String, config: ChatConfig },
    /// Tombstone: removes the chats-map row; the session doc remains.
    #[serde(rename_all = "camelCase")]
    DeleteChat { chat_id: String },
    #[serde(rename_all = "camelCase")]
    RenameDevice { device_id: String, name: String },
    /// Unpair a device: tombstones its registry row so it drops out of sync
    /// and continues in local-only mode. Refused for THIS device.
    #[serde(rename_all = "camelCase")]
    DeleteDevice { device_id: String },
    /// LWW bot edit from any device: the bot settings form writes every
    /// editable field at once (`null` clears an optional one).
    #[serde(rename_all = "camelCase")]
    UpdateBot {
        bot_id: String,
        name: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        instructions: Option<String>,
        scope: cypher_proto::BotScope,
        /// Absent from older clients: the capabilities are left alone.
        #[serde(default)]
        capabilities: Option<cypher_proto::BotCapabilities>,
        /// Absent from older clients: left alone, like the capabilities.
        #[serde(default)]
        plans: Option<cypher_proto::PlanSettings>,
        #[serde(default)]
        session_choice: Option<cypher_proto::SessionChoice>,
        /// Absent from older clients: left alone.
        #[serde(default)]
        topics: Option<cypher_proto::TopicSettings>,
    },
    /// The bot's kill switch: no routine runs and no new work starts.
    #[serde(rename_all = "camelCase")]
    SetBotPaused { bot_id: String, paused: bool },
    /// Approve or cancel a proposed plan (its host starts the work).
    /// `level`: the permission level picked on the card as it is approved
    /// (absent: the one it was proposed at).
    #[serde(rename_all = "camelCase")]
    ResolveBotPlan {
        work_id: String,
        approve: bool,
        #[serde(default)]
        level: Option<cypher_proto::SandboxLevel>,
    },
    /// The owner's choice of a live plan's permission level: before it is
    /// approved, or while it runs (its host gives it to every session it
    /// started, its coordinating session and the ones it starts next).
    /// Owner-only: a Mutate, never a bot tool, refused on the agent socket.
    #[serde(rename_all = "camelCase")]
    SetBotWorkLevel {
        work_id: String,
        level: cypher_proto::SandboxLevel,
    },
    /// Stop running work and every session it started.
    #[serde(rename_all = "camelCase")]
    StopBotWork { work_id: String },
    /// Give a running plan more time: `minutes` on top of its limit.
    #[serde(rename_all = "camelCase")]
    AddBotWorkTime { work_id: String, minutes: u32 },
    /// Delete finished work and its background session; the sessions it
    /// started in projects stay.
    #[serde(rename_all = "camelCase")]
    DeleteBotWork { work_id: String },
    /// Approve or decline an action a bot thread is waiting on.
    #[serde(rename_all = "camelCase")]
    ResolveBotApproval { approval_id: String, approve: bool },
    /// Create or edit a routine's definition (its run state is the host's).
    #[serde(rename_all = "camelCase")]
    SaveBotRoutine { routine: cypher_proto::BotRoutine },
    #[serde(rename_all = "camelCase")]
    DeleteBotRoutine { routine_id: String },
    /// Run a routine once now.
    #[serde(rename_all = "camelCase")]
    RunBotRoutine {
        routine_id: String,
        /// Extra instructions for this run only.
        #[serde(default)]
        note: Option<String>,
    },
    /// Remove a sidebar shortcut (the agent makes them, docs §13.1).
    #[serde(rename_all = "camelCase")]
    DeleteBotShortcut { shortcut_id: String },
    /// Put a workspace's shortcuts in this order (ids, first to last).
    #[serde(rename_all = "camelCase")]
    OrderBotShortcuts {
        bot_id: String,
        shortcut_ids: Vec<String>,
    },
    /// A connection's reply mode and narrowed scope.
    #[serde(rename_all = "camelCase")]
    UpdateBotConnection {
        connection_id: String,
        reply_mode: cypher_proto::ReplyMode,
        #[serde(default)]
        scope: Option<cypher_proto::BotScope>,
    },
    /// Revoke a connection on both sides (its host tells the Edge).
    #[serde(rename_all = "camelCase")]
    RevokeBotConnection { connection_id: String },
    #[serde(rename_all = "camelCase")]
    RevokeBotInvite { invite_id: String },
    /// Send (optionally edited) or decline an answer drafted in Review mode.
    #[serde(rename_all = "camelCase")]
    ReviewBotExchange {
        exchange_id: String,
        send: bool,
        #[serde(default)]
        text: Option<String>,
    },
    /// The owner's rewording of a decision (docs/design/workspace-segments.md
    /// §6.4): 1–300 characters; an empty text is refused (undo it instead).
    #[serde(rename_all = "camelCase")]
    EditBotDecision { decision_id: String, text: String },
    /// Undo (or, with `undone: false`, restore) a decision.
    #[serde(rename_all = "camelCase")]
    UndoBotDecision { decision_id: String, undone: bool },
    /// Summarize a topic again: a `fallback` (or done) row back to `pending`.
    #[serde(rename_all = "camelCase")]
    RetryBotTopicSummary { segment_id: String },
    /// Owner acknowledged a finished work item (`BotWork.lastSeenAt`).
    #[serde(rename_all = "camelCase")]
    MarkBotWorkSeen {
        work_id: String,
        #[serde(default)]
        at: Option<i64>,
    },
    /// Owner opened/acknowledged a standing routine's latest run (`BotRoutine.lastSeenRunAt`).
    #[serde(rename_all = "camelCase")]
    MarkBotRoutineSeen {
        routine_id: String,
        #[serde(default)]
        at: Option<i64>,
    },
    /// Undo the migration of a workspace chat into topics (§9.4).
    #[serde(rename_all = "camelCase")]
    RevertTopicMigration { bot_id: String },
    /// Tombstone a bot with its chat. Its host stops its run and removes its
    /// folder.
    #[serde(rename_all = "camelCase")]
    DeleteBot { bot_id: String },
    /// Synced seen marker (LWW + monotonic guard): clears the "completed"
    /// badge on every device. `at` is epoch ms; default = now.
    #[serde(rename_all = "camelCase")]
    MarkChatSeen {
        chat_id: String,
        #[serde(default)]
        at: Option<i64>,
    },
    /// Development builds only: upsert a fake peer device row (mock data for
    /// judging multi-device / offline-host UI). `lastSeenAt` is epoch ms;
    /// omitted = never seen, i.e. offline.
    #[cfg(feature = "development")]
    #[serde(rename_all = "camelCase")]
    SeedDevice {
        device_id: String,
        name: String,
        #[serde(default = "seed_device_platform")]
        platform: String,
        #[serde(default)]
        last_seen_at: Option<i64>,
    },
    /// Development builds only: write (or, with `delete`, tombstone) any bot
    /// record row as given, for judging the Botboard with realistic data.
    #[cfg(feature = "development")]
    #[serde(rename_all = "camelCase")]
    SeedBotRecord {
        kind: String,
        id: String,
        #[serde(default)]
        fields: serde_json::Map<String, serde_json::Value>,
        #[serde(default)]
        delete: bool,
    },
}

#[cfg(feature = "development")]
fn seed_device_platform() -> String {
    "linux".to_string()
}

#[derive(Debug, Deserialize)]
pub(super) struct PathParams {
    pub(super) path: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct UrlParams {
    pub(super) url: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct NameParams {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CheckoutDiffParams {
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) mode: String,
    pub(super) base_ref: Option<String>,
    pub(super) chat_id: Option<String>,
    pub(super) commit_sha: Option<String>,
    /// A recorded round's tree pair (`trees` mode).
    pub(super) base_tree: Option<String>,
    pub(super) target_tree: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GitHistoryParams {
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) cursor: usize,
    #[serde(default = "default_git_history_limit")]
    pub(super) limit: usize,
}

fn default_git_history_limit() -> usize {
    crate::git::repos::GIT_HISTORY_DEFAULT_LIMIT
}

#[derive(Debug, Deserialize)]
pub(super) struct GithubIssueParams {
    pub(super) repo: String,
    pub(super) number: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResolveGitRefParams {
    pub(super) chat_id: String,
    /// A workspace's own chat: resolve in this granted project's checkout
    /// (see [`WorkspaceFileParams::root_space_id`]).
    #[serde(default)]
    pub(super) root_space_id: Option<String>,
    /// Rejected on git ref resolution (read-only folder grants allow file reads only).
    #[serde(default)]
    pub(super) root_grant_id: Option<String>,
    #[serde(rename = "ref")]
    pub(super) git_ref: cypher_proto::GitRef,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GithubLoginParams {
    pub(super) login_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeleteScratchDirParams {
    pub(super) chat_id: String,
    pub(super) path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StartSideChatParams {
    pub(super) parent_chat_id: String,
    pub(super) source: SideChatSource,
    pub(super) selected_text: String,
    #[serde(default)]
    pub(super) origin: Option<AgentQuote>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SendSideChatParams {
    pub(super) side_chat_id: String,
    pub(super) request: RunRequest,
    #[serde(default)]
    pub(super) message_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SideChatIdParams {
    pub(super) side_chat_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RespondSideChatInputParams {
    pub(super) side_chat_id: String,
    pub(super) request_id: String,
    pub(super) answers: Vec<UserInputAnswer>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OwnerWordsParams {
    pub(super) chat_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WatchAgentEventsParams {
    pub(super) chat_id: String,
    #[serde(default)]
    pub(super) after_seq: Option<u64>,
}

/// `SteerBotWork` RPC parameters (forwardable, owner-only, `chat_content: true`;
/// docs/design/work-v2.md §7).
///
/// **E2E invariant:** `prompt` is delivered ONLY over the E2E-encrypted
/// `SessionCommandPayload::Steer` channel on `BotWork::steer_target_chat_id()`,
/// NEVER stored in plaintext on `BotWork` registry rows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SteerBotWorkParams {
    pub(super) work_id: String,
    pub(super) prompt: String,
    #[serde(default)]
    pub(super) message_id: Option<String>,
}
