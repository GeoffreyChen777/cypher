//! cypher-rpc — the typed control plane (UiRpc / ControlRpc) over the private Unix-socket
//! IPC ([`LocalListener`], [`connect_local`]), in-memory channels, and the device-room relay
//! transport ({s,k,to,from} frames — [`device_room`]).
//!
//! Framing: ndjson envelopes, one JSON object per WebSocket text message (or per line on
//! byte transports), matching the shape of zeron's Effect RPC without the Effect runtime:
//!
//! - client → server: `{id, method, params}` to invoke, `{id, cancel: true}` to stop a stream;
//! - server → client: `{id, ok}` / `{id, err}` for unary calls,
//!   `{id, item}`* then `{id, done: true}` (or `{id, err}`) for streams.
//!
//! The server dispatches into an [`RpcService`]; the [`RpcClient`] offers `call` and
//! `subscribe`. Both ends run over any pair of string channels, so the in-memory transport
//! ([`memory_client`]) exercises the exact same code path as the socket and relay ones.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

mod client;
pub mod device_room;
mod local;
mod server;

pub use client::{ComputerUsePermissionPromptOutcome, Redial, RpcClient};
pub use device_room::{
    DeviceFrameHeader, DeviceLink, HostRelay, HostRelayConfig, JoinHandler, LinkCache,
    LinkCacheConfig, NoTrust, NudgeHandler, PeerTrust, PresenceCheck, StaticToken, TokenSource,
    decode_device_frame, device_room_ws_url, encode_device_frame,
};
pub use local::{
    LOCAL_HANDSHAKE_TIMEOUT, LocalListener, connect_local, connect_local_with_timeout, probe_local,
};

/// Lock a mutex, ignoring poisoning: every critical section leaves its data
/// consistent, so one panicking task must not wedge the transport.
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
use server::serve_connection;

/// RPC method names — single source of truth for both ends.
pub mod methods {
    pub const LIST_HARNESSES: &str = "ListHarnesses";
    /// Flip a harness's enablement on the target device (Settings → Agents);
    /// replies with the device's fresh `ListHarnesses` catalog.
    pub const SET_HARNESS_ENABLED: &str = "SetHarnessEnabled";
    /// Settings → Providers → Antigravity (beta) on the target device
    /// (docs/design/antigravity.md §Q7): `{probe?: bool}` → `AgyStatus`
    /// (`probe: true` starts agy once to learn the sign-in state; no prompt,
    /// no quota).
    pub const GET_ANTIGRAVITY_STATUS: &str = "GetAntigravityStatus";
    /// `{enabled}` → `AgyStatus`. Off by default; the desktop's Connect
    /// turns it on and Disconnect off.
    pub const SET_ANTIGRAVITY_ENABLED: &str = "SetAntigravityEnabled";
    /// Install Cypher's agy plugin (`agy plugin install`) → `AgyStatus`.
    pub const CONNECT_ANTIGRAVITY: &str = "ConnectAntigravity";
    /// Uninstall it (`agy plugin uninstall cypher-antigravity`) → `AgyStatus`.
    pub const DISCONNECT_ANTIGRAVITY: &str = "DisconnectAntigravity";
    /// `{method?}`: without a method, `{signInCommand, status}` (the desktop
    /// opens a terminal running it); with one, ACP `authenticate` through
    /// the driver (agy opens the browser) → `{status}`.
    pub const ANTIGRAVITY_SIGN_IN: &str = "AntigravitySignIn";
    /// ACP `logout` through the driver → `AgyStatus`.
    pub const ANTIGRAVITY_SIGN_OUT: &str = "AntigravitySignOut";
    pub const LIST_PI_PACKAGES: &str = "ListPiPackages";
    pub const INSTALL_PI: &str = "InstallPi";
    pub const INSTALL_PI_PACKAGE: &str = "InstallPiPackage";
    pub const SET_PI_PACKAGE_ENABLED: &str = "SetPiPackageEnabled";
    /// Download/install state for Cypher's isolated Pi runtime.
    pub const PI_RUNTIME_STATUS: &str = "PiRuntimeStatus";
    /// Subagent profiles (`agents/*.md`) discoverable on the target device —
    /// the extension's built-ins with the user's overrides applied.
    pub const LIST_PI_SUBAGENTS: &str = "ListPiSubagents";
    /// Create, edit or rename one user-level subagent profile; replies with
    /// the device's fresh `ListPiSubagents` list.
    pub const SAVE_PI_SUBAGENT: &str = "SavePiSubagent";
    /// Remove a user-level profile. A built-in cannot be deleted — deleting an
    /// override restores it.
    pub const DELETE_PI_SUBAGENT: &str = "DeletePiSubagent";
    pub const GET_PI_TRANSLATION_SETTINGS: &str = "GetPiTranslationSettings";
    pub const SET_PI_TRANSLATION_SETTINGS: &str = "SetPiTranslationSettings";
    pub const DETECT_PI_LANGUAGE: &str = "DetectPiLanguage";
    /// The owner's own words in a chat as of now, for the permission
    /// extension of a run on this device (unary, host-local): `{chatId}` →
    /// `{words}`, the JSON `CYPHER_OWNER_WORDS` carries or null. A run's
    /// process outlives the turn it was started for, so its environment
    /// lacks what the owner wrote since.
    pub const OWNER_WORDS: &str = "OwnerWords";
    /// The permission level a run on this device is held to now, for its
    /// permission extension (unary, host-local): `{chatId}` → `{level}`, a
    /// `SandboxLevel` wire name or null. The extension asks when the chat's
    /// level file changes, before it takes a higher level than it runs at.
    pub const PERMISSION_LEVEL: &str = "PermissionLevel";
    /// The permission extension's settings on the target device
    /// (`permissions.json`) and whether the device can sandbox.
    pub const GET_PI_PERMISSION_SETTINGS: &str = "GetPiPermissionSettings";
    /// Save the Settings → Permissions fields; replies with the fresh snapshot.
    pub const SET_PI_PERMISSION_SETTINGS: &str = "SetPiPermissionSettings";
    pub const LIST_PI_PROVIDERS: &str = "ListPiProviders";
    pub const SAVE_PI_PROVIDER: &str = "SavePiProvider";
    pub const REFRESH_PI_PROVIDER: &str = "RefreshPiProvider";
    pub const LOGOUT_PI_PROVIDER: &str = "LogoutPiProvider";
    pub const REMOVE_PI_PROVIDER: &str = "RemovePiProvider";
    pub const BEGIN_PI_PROVIDER_LOGIN: &str = "BeginPiProviderLogin";
    pub const PI_PROVIDER_LOGIN_STATUS: &str = "PiProviderLoginStatus";
    pub const COMPLETE_PI_PROVIDER_LOGIN: &str = "CompletePiProviderLogin";
    pub const CANCEL_PI_PROVIDER_LOGIN: &str = "CancelPiProviderLogin";
    /// Current Pi CLI + package update facts, then every six-hour refresh or
    /// apply transition.
    pub const PI_UPDATE_STATUS: &str = "PiUpdateStatus";
    /// Run one Runtime manifest check NOW instead of waiting for the six-hour
    /// sweep, and reply with the resulting `PiUpdateStatus`. Same semantics as
    /// that sweep: a newer bundle installs itself, so the reply lands after the
    /// install and live progress arrives on `PiUpdateStatus`.
    pub const CHECK_PI_UPDATE: &str = "CheckPiUpdate";
    /// Explicit retry/repair of the latest isolated Pi runtime bundle.
    pub const APPLY_PI_UPDATES: &str = "ApplyPiUpdates";
    pub const LIST_MCP_SERVERS: &str = "ListMcpServers";
    pub const ADD_MCP_SERVERS: &str = "AddMcpServers";
    pub const REMOVE_MCP_SERVER: &str = "RemoveMcpServer";
    pub const SET_MCP_SERVER_ENABLED: &str = "SetMcpServerEnabled";
    pub const START_MCP_AUTH: &str = "StartMcpAuth";
    pub const BEGIN_MCP_LOGIN: &str = "BeginMcpLogin";
    pub const MCP_LOGIN_STATUS: &str = "McpLoginStatus";
    pub const COMPLETE_MCP_LOGIN: &str = "CompleteMcpLogin";
    pub const CANCEL_MCP_LOGIN: &str = "CancelMcpLogin";
    pub const LOGOUT_MCP_SERVER: &str = "LogoutMcpServer";
    pub const LIST_MODELS: &str = "ListModels";
    pub const GET_TITLE_MODEL_SETTINGS: &str = "GetTitleModelSettings";
    pub const SET_TITLE_MODEL_SETTINGS: &str = "SetTitleModelSettings";
    /// The target device's context recovery settings (Settings → Agents).
    pub const GET_CONTEXT_RECOVERY_SETTINGS: &str = "GetContextRecoverySettings";
    /// Save them; replies with the saved settings.
    pub const SET_CONTEXT_RECOVERY_SETTINGS: &str = "SetContextRecoverySettings";
    /// Retired with pi-claude-bridge (phase 4b): a host answers both with an
    /// error saying why, which desktops up to 0.4.10 show in Settings →
    /// Providers → Claude. Still forwarded, so a remote host answers.
    pub const GET_WEB_SEARCH_FALLBACK: &str = "GetWebSearchFallback";
    /// The target device's `APPEND_SYSTEM.md` (Settings → Agents).
    pub const GET_APPEND_SYSTEM_PROMPT: &str = "GetAppendSystemPrompt";
    /// Save it (blank removes it); replies with the saved text.
    pub const SET_APPEND_SYSTEM_PROMPT: &str = "SetAppendSystemPrompt";
    pub const SET_WEB_SEARCH_FALLBACK: &str = "SetWebSearchFallback";
    pub const LIST_COMMANDS: &str = "ListCommands";
    /// What the Pi plugins' per-chat switches are set to (GPT Fast mode,
    /// adaptive orchestration, the current goal), read from the chat's Pi
    /// session on its host device. Params `{chatId?}`; without a chat (or a
    /// session yet) the reply carries the plugins' defaults.
    pub const PI_SESSION_MODES: &str = "PiSessionModes";
    /// Set a native Claude chat's Fast mode (the `/` menu's toggle; the
    /// engine sends the driver `level {fastMode}`). Params `{chatId,
    /// enabled}`; reply `{applied, enabled}`. Pi chats keep `/fast`.
    pub const SET_CHAT_FAST_MODE: &str = "SetChatFastMode";
    /// A chat's goal (docs/design/commands.md §3): params `{chatId, action:
    /// start|edit|pause|resume|clear|status, objective?, tokens?, time?,
    /// replace?}`; reply `{reply, warning, goal}`. On the chat's host.
    pub const SET_CHAT_GOAL: &str = "SetChatGoal";
    /// The owner is typing in a chat's composer (`{chatId}`, every 3 s while
    /// the draft is non-empty): its goal holds its next message (§3.5).
    pub const NOTE_COMPOSING: &str = "NoteComposing";
    /// A chat's goal as `{goal, status, automaticLimit}` frames (stream,
    /// `{chatId}`): now, then on every change (the goal strip, §3.8).
    pub const WATCH_CHAT_GOAL: &str = "WatchChatGoal";
    /// The host's goal limits `{automaticTurns, noProgressTurns,
    /// retryUsageLimits}` (`null` limit: unlimited); Set replies with them.
    pub const GET_GOAL_SETTINGS: &str = "GetGoalSettings";
    pub const SET_GOAL_SETTINGS: &str = "SetGoalSettings";
    /// The owner's custom commands (docs/design/commands.md §5): every
    /// `customCommands` row, by name.
    pub const LIST_CUSTOM_COMMANDS: &str = "ListCustomCommands";
    /// Create or edit a custom command: params `{command: {name,
    /// description, argumentHint?, body, scope: "you" | {project}},
    /// previousId?}`; reply the saved row (a rename or a new scope moves it).
    pub const SAVE_CUSTOM_COMMAND: &str = "SaveCustomCommand";
    /// Delete a custom command: params `{id}`; reply `{deleted}`.
    pub const DELETE_CUSTOM_COMMAND: &str = "DeleteCustomCommand";
    /// The command files on a device (Claude Code's and Pi's, §5.5), shown
    /// read-only for import: reply `[CommandFile]`.
    pub const LIST_COMMAND_FILES: &str = "ListCommandFiles";
    pub const QUEUE_COMMAND: &str = "QueueCommand";
    /// Re-issue a failed/expired durable message command with a fresh command
    /// id while preserving its logical message identity.
    pub const RETRY_COMMAND: &str = "RetryCommand";
    /// Dismiss a failed/expired durable message command's "Send failed" row
    /// (and its message's earlier failed attempts). Params
    /// `{chatId, commandId}`; replies `{commandIds}`, the ids dismissed. The
    /// doc records it in its `dismissedCommands` map, beside the ledger, so
    /// it syncs to every device without touching the host's outcome.
    pub const DISMISS_COMMAND: &str = "DismissCommand";
    /// The sender gave up on a queue-first Run's uploads. Params
    /// `{chatId, uploadIds, dismissMessageId?}`; replies `{}`. The doc
    /// records the ids in its `failedUploads` map, so the host rejects the
    /// Run waiting on them at once instead of holding the chat's queue for
    /// the whole grace window; `dismissMessageId` also dismisses that
    /// message's attempts (the composer took the draft back).
    pub const FAIL_UPLOADS: &str = "FailUploads";
    pub const WATCH_DOC_MESSAGES: &str = "WatchDocMessages";
    /// Durable command ledger of one chat (forwardable stream, params
    /// `{chatId}`): the current command list first, then every doc change.
    /// The UI projects Queued / Failed / Retrying from these entries — the
    /// authoritative source over the local optimistic overlay.
    pub const WATCH_DOC_COMMANDS: &str = "WatchDocCommands";
    /// One plan's full text in its workspace chat's doc (forwardable stream,
    /// params `{chatId, workId}`; docs/design/plan-body.md §5): the doc's
    /// `planBodies[workId]` as `{plan?, result?}` now, then again whenever it
    /// changes. The engine opens the chat's doc, joining its room as a
    /// client when another device hosts the chat; the app shows a part only
    /// when its rev matches the row's.
    pub const WATCH_PLAN_BODY: &str = "WatchPlanBody";
    /// Nudge every open room client to verify liveness NOW (window focus,
    /// app foregrounded). No params; IPC-only. Each room ignores the hint
    /// unless it has been broadcast-quiet ≥30s, so this is cheap to spam.
    pub const PROBE_SYNC: &str = "ProbeSync";
    pub const NOTIFICATION_ACTIVITY: &str = "ReportNotificationActivity";
    /// Live sync introspection (`cypher sync` / debug surfaces): per-room
    /// connection state, last pushed-frame/ack ages, rejoin/probe/resync
    /// counters for the workspace room and every open chat doc. No params;
    /// IPC-only.
    pub const SYNC_STATUS: &str = "SyncStatus";
    pub const WATCH_CHATS: &str = "WatchChats";
    pub const WATCH_DEVICES: &str = "WatchDevices";
    pub const WATCH_SESSIONS: &str = "WatchSessions";
    /// Spaces registry (device+folder pairs) from the workspace doc.
    pub const WATCH_SPACES: &str = "WatchSpaces";
    /// Entity mutations against the workspace doc.
    /// Params are tagged `{op: createChat|createSpace|renameSpace|deleteSpace|
    /// renameChat|setChatArchived|deleteChat|renameDevice|deleteDevice|markChatSeen, …}`.
    pub const MUTATE: &str = "Mutate";
    /// This engine runtime's fixed identity → `{deviceId, workspaceScope}`
    /// (IPC-only; never relay-forwarded — the answer is about whichever engine
    /// you are directly connected to).
    pub const ENGINE_INFO: &str = "EngineInfo";
    /// Readiness barrier for the engine runtime. The call completes once stores
    /// and journals are assembled, or fails with the assembly error.
    pub const ENGINE_READY: &str = "EngineReady";
    /// Ask a headless IPC owner to drain its runtime and exit successfully.
    /// Headed IPC owners do not implement this method: closing another app's
    /// engine behind its windows would leave that process unusable.
    pub const STOP_ENGINE: &str = "StopEngine";
    pub const AUTH_STATUS: &str = "AuthStatus";
    // Auth mutations (IPC-only).
    pub const SIGN_IN: &str = "SignIn";
    pub const SIGN_IN_HEADLESS: &str = "SignInHeadless";
    pub const COMPLETE_SIGN_IN: &str = "CompleteSignIn";
    pub const SIGN_OUT: &str = "SignOut";
    pub const LIST_ORGS: &str = "ListOrgs";
    pub const CREATE_ORG: &str = "CreateOrg";
    pub const SELECT_ORG: &str = "SelectOrg";
    /// One-time local→synced profile import: what's importable (unary).
    pub const LOCAL_IMPORT_STATUS: &str = "LocalImportStatus";
    /// One-time local→synced profile import: run it (stream of progress items).
    pub const IMPORT_LOCAL_WORKSPACE: &str = "ImportLocalWorkspace";
    // Repos / worktrees / folders (ControlRpc, relay-forwardable).
    pub const LIST_REPOS: &str = "ListRepos";
    pub const ADD_REPO: &str = "AddRepo";
    pub const CLONE_REPO: &str = "CloneRepo";
    pub const CREATE_REPO: &str = "CreateRepo";
    pub const LIST_BRANCHES: &str = "ListBranches";
    pub const LIST_REFS: &str = "ListRefs";
    pub const LIST_GIT_HISTORY: &str = "ListGitHistory";
    /// Update remote-tracking refs without changing HEAD, the index, or files.
    pub const FETCH_ALL: &str = "FetchAll";
    pub const SWITCH_REF: &str = "SwitchRef";
    pub const LIST_FOLDERS: &str = "ListFolders";
    /// Fuzzy relative-path search rooted in a known chat or space checkout;
    /// {query, chatId | spaceId, path?, rootSpaceId?} (`rootSpaceId` with
    /// `chatId`, as for the file RPCs).
    pub const SEARCH_FILES: &str = "SearchFiles";
    /// `#` issue completion for a chat or space checkout, answered with the
    /// host device's GitHub credential; {chatId | spaceId, path?, query}.
    pub const SEARCH_GITHUB_ISSUES: &str = "SearchGithubIssues";
    /// Bounded send-time snapshot of one issue; {repo, number}.
    pub const GET_GITHUB_ISSUE: &str = "GetGithubIssue";
    /// The hover card of a pull request, issue or commit a chat reply
    /// mentions, answered on the chat's host; {chatId, rootSpaceId?, ref:
    /// `GitRef`} → `GitRefResolution`. Commits come from the checkout's git,
    /// numbers from GitHub (cached briefly); a failure is a quiet
    /// `unavailable`, never an error.
    pub const RESOLVE_GIT_REF: &str = "ResolveGitRef";
    // GitHub sign-in (relay-forwardable — every device holds its own login).
    pub const GITHUB_ACCOUNT_STATUS: &str = "GithubAccountStatus";
    /// Device-flow sign-in with the Cypher GitHub App; the target engine
    /// polls GitHub and stores the token itself.
    pub const START_GITHUB_LOGIN: &str = "StartGithubLogin";
    pub const POLL_GITHUB_LOGIN: &str = "PollGithubLogin";
    pub const CANCEL_GITHUB_LOGIN: &str = "CancelGithubLogin";
    pub const SIGN_OUT_GITHUB: &str = "SignOutGithub";
    /// The folders a chat's Files and Changes panels or read-only previews may
    /// open; {chatId} → `[ChatFileRoot]`. A session: its checkout, then any
    /// session-scoped read-only folder grants. A workspace's own chat: its
    /// private folder, then each granted project on its host device, then any
    /// session-scoped read-only folder grants.
    pub const LIST_CHAT_FILE_ROOTS: &str = "ListChatFileRoots";
    /// Grant one chat session read-only file preview access to an outside
    /// directory (or a file's parent directory) on the chat's host device;
    /// `{chatId, path}` → `[ChatFileRoot]`.
    pub const GRANT_CHAT_READ_ROOT: &str = "GrantChatReadRoot";
    /// Read-only browser; {chatId, cwd, path, rootSpaceId?}. cwd must still
    /// be the chat's assigned checkout, and path is relative with no symlink
    /// traversal. Every file RPC below takes the optional `rootSpaceId`: a
    /// workspace's own chat names a granted project to address its folder
    /// instead of the chat's own.
    pub const LIST_WORKSPACE_FILES: &str = "ListWorkspaceFiles";
    pub const READ_WORKSPACE_FILE: &str = "ReadWorkspaceFile";
    /// Replace the text of an EXISTING regular file; {chatId, cwd, path,
    /// text}. Same checkout/path rules as the reads (no creation, no symlink
    /// traversal, bounded size).
    pub const WRITE_WORKSPACE_FILE: &str = "WriteWorkspaceFile";
    /// One base64 slice of a regular file's bytes; {chatId, cwd, path,
    /// offset}. Image previews and hex views.
    pub const READ_WORKSPACE_FILE_CHUNK: &str = "ReadWorkspaceFileChunk";
    /// The file manager's mutations, under the same checkout/path rules as
    /// the reads. Create an empty file or a folder; {.., path, directory}.
    pub const CREATE_WORKSPACE_ENTRY: &str = "CreateWorkspaceEntry";
    /// Import: offset 0 creates the file (never replacing one), later
    /// slices append exactly at its end; {.., path, offset, data}.
    pub const WRITE_WORKSPACE_FILE_CHUNK: &str = "WriteWorkspaceFileChunk";
    /// Rename/move without replacing anything; {.., path, to}.
    pub const MOVE_WORKSPACE_ENTRY: &str = "MoveWorkspaceEntry";
    /// Copy a file or folder tree to a new path; {.., path, to}.
    pub const COPY_WORKSPACE_ENTRY: &str = "CopyWorkspaceEntry";
    /// Move to the host's Trash, or remove for good; {.., path, permanent}.
    pub const DELETE_WORKSPACE_ENTRY: &str = "DeleteWorkspaceEntry";
    pub const CREATE_WORKTREE: &str = "CreateWorktree";
    pub const DELETE_WORKTREE: &str = "DeleteWorktree";
    // Quick-chat scratch folders live on the chat's host device.
    pub const CREATE_SCRATCH_DIR: &str = "CreateScratchDir";
    pub const DELETE_SCRATCH_DIR: &str = "DeleteScratchDir";
    // Terminals (ControlRpc, relay-forwardable; SubscribeTerminal streams).
    pub const OPEN_TERMINAL: &str = "OpenTerminal";
    pub const SUBSCRIBE_TERMINAL: &str = "SubscribeTerminal";
    pub const WRITE_TERMINAL: &str = "WriteTerminal";
    pub const RESIZE_TERMINAL: &str = "ResizeTerminal";
    pub const CLOSE_TERMINAL: &str = "CloseTerminal";
    /// Checkout-diff stream for the target device's chats (DataRpc,
    /// relay-forwardable — diffs are produced where the checkout lives).
    pub const WATCH_CHECKOUT_DIFFS: &str = "WatchCheckoutDiffs";
    pub const GET_CHECKOUT_DIFF: &str = "GetCheckoutDiff";
    pub const GET_CHECKOUT_FILE_DIFF_TEXT: &str = "GetCheckoutFileDiffText";
    // Uploads / attachments (ControlRpc, relay-forwardable — target the chat's host device).
    pub const UPLOAD_CHUNK: &str = "UploadChunk";
    pub const UPLOAD_COMMIT: &str = "UploadCommit";
    pub const READ_ATTACHMENT_CHUNK: &str = "ReadAttachmentChunk";
    /// Lazy full-tool-output fetch from the R2 sidecar by doc-resident ref
    /// (chat2-sync A3). Edge-direct from any device — never relay-forwarded.
    pub const FETCH_TOOL_BLOB: &str = "FetchToolBlob";
    // Updates (ControlRpc, relay-forwardable — a device reports/applies its own
    // binary's update). Stream: current UpdateStatus, then every change.
    pub const UPDATE_STATUS: &str = "UpdateStatus";
    /// Run one release check now and return the resulting UpdateStatus.
    pub const CHECK_UPDATE: &str = "CheckUpdate";
    /// The user returned to the app. Wakes the release checker so a release
    /// published while they were away is visible on return rather than at the
    /// next tick. Rate-limited by the engine, so it is safe to call on every
    /// window activation; replies `{woke}` and never blocks on the network.
    pub const UPDATE_ON_ACTIVATION: &str = "UpdateOnActivation";
    /// Download + apply the newest release on the target device (symlink-managed
    /// installs; the service restart is scheduled after the reply flushes).
    pub const APPLY_UPDATE: &str = "ApplyUpdate";
    /// Cypher child-subagent bridge (IPC-only, unary): idempotently create the
    /// same-device child Chat for `(parentChatId, runId)` and queue its initial
    /// durable Pi run; replies `{childChatId}`. See `StartSubagent` in the
    /// engine RPC + docs/design/pi-rpc.md.
    pub const START_SUBAGENT: &str = "StartSubagent";
    /// Cypher child-subagent bridge (IPC-only, stream): replayable agent events
    /// for a chat (journal replay after `afterSeq`, then live) — the parent
    /// extension observes the child's terminal `Done`/result through this.
    pub const WATCH_AGENT_EVENTS: &str = "WatchAgentEvents";
    // Selected-text Side Chats: temporary engine-hosted chats
    // opened from a settled selection. All are relay-forwardable — the parent
    // chat's host device owns the side chat, so every call carries
    // `targetDeviceId` (see the engine `side_chats` module).
    /// Open a temporary Side Chat from a settled selection (unary).
    pub const START_SIDE_CHAT: &str = "StartSideChat";
    /// Send a user turn into a Side Chat (unary). The FIRST send injects the
    /// stored selection + bounded parent context into the effective
    /// `agentPrompt`; later sends resume normally.
    pub const SEND_SIDE_CHAT: &str = "SendSideChat";
    /// Interrupt a Side Chat's live run (unary).
    pub const INTERRUPT_SIDE_CHAT: &str = "InterruptSideChat";
    /// Answer an in-flight input request in a Side Chat (unary).
    pub const RESPOND_SIDE_CHAT_INPUT: &str = "RespondSideChatInput";
    /// Private live status stream for one Side Chat (stream) — never the
    /// public WatchSessions stream.
    pub const WATCH_SIDE_CHAT_STATUS: &str = "WatchSideChatStatus";
    /// Promote a Side Chat into a normal root chat (unary, idempotent).
    pub const PROMOTE_SIDE_CHAT: &str = "PromoteSideChat";
    /// Dispose an UNPROMOTED Side Chat: interrupt the run and drop all
    /// ephemeral state (unary, no-op after promotion).
    pub const DISPOSE_SIDE_CHAT: &str = "DisposeSideChat";
    /// Fork a settled transcript prefix into a NEW durable root chat on the
    /// source chat's host device (unary, idempotent by the client-minted
    /// `requestId` = target chat id). Session Fork is Pi-only in v1.
    pub const FORK_SESSION: &str = "ForkSession";
    /// Rewind a chat IN PLACE on its host device (unary): truncate the
    /// transcript at a settled anchor and re-point the SAME chat at a
    /// freshly materialized, truncated Pi session. Pi-only, like the fork.
    pub const REWIND_SESSION: &str = "RewindSession";
    // Agent bots (docs/design/agent-bots.md). Edits and deletes ride `Mutate`
    // (`updateBot`, `deleteBot`) like other registry rows.
    /// Create a bot hosted on the target device (unary): its private folder,
    /// its chat and its registry row; replies with the `Bot`.
    pub const CREATE_BOT: &str = "CreateBot";
    /// Move an existing workspace to the target device in place (unary,
    /// routed via `targetDeviceId` to the destination host): params
    /// `{botId, forceOffline?, scope?}`; replies
    /// `{bot, previousHostDeviceId, previousChatId, newChatId, warnings}`.
    pub const MIGRATE_BOT: &str = "MigrateBot";
    /// The registry's bot rows (stream).
    pub const WATCH_BOTS: &str = "WatchBots";
    /// Every bot record (plans, notes, routines, tasks, activity, approvals,
    /// connections, invites, exchanges) as one frame per change.
    pub const WATCH_BOT_RECORDS: &str = "WatchBotRecords";
    /// Create an invite to connect another user's bot (runs on the bot's
    /// host, which publishes the bot's room first). Params `{botId}`; replies
    /// `{inviteId, code, expiresAt}`. The code is shown once, never stored.
    pub const CREATE_BOT_INVITE: &str = "CreateBotInvite";
    /// Redeem another user's invite code for one of your bots (on its host).
    /// Params `{botId, code}`; replies with the new connection record.
    pub const REDEEM_BOT_INVITE: &str = "RedeemBotInvite";
    /// One bot tool call from a bot run's extension (unary, host-local):
    /// `{chatId, tool, args}` → `{text}`. The engine resolves the bot from
    /// `chatId` and enforces its scope.
    pub const BOT_TOOL: &str = "BotTool";
    /// A workspace chat's history search across its topics
    /// (docs/design/workspace-segments.md §12.3), answered by the
    /// workspace's host (forwardable): `{botId, query, limit?}` →
    /// `{hits: [{segmentId, chatId, seq, entryId, at, role, excerpt,
    /// matches, score}], unstored, notIndexed}`, best first.
    pub const SEARCH_WORKSPACE_HISTORY: &str = "SearchWorkspaceHistory";
    /// The frozen block a topic's agent started with (forwardable):
    /// `{chatId}` → `{text, builtAt?}`.
    pub const GET_TOPIC_DIGEST: &str = "GetTopicDigest";
    /// The migration's dry run (forwardable): `{botId}` → `{ranges: [{n,
    /// firstAt, lastAt, entries, ownerMessages, bytes, firstOwnerMessage}]}`.
    /// Writes nothing.
    pub const PREVIEW_TOPIC_CUT: &str = "PreviewTopicCut";
    /// Open a new parallel topic in a workspace on its host (forwardable):
    /// `OpenWorkspaceTopicRequest` → `OpenWorkspaceTopicReply`.
    pub const OPEN_WORKSPACE_TOPIC: &str = "OpenWorkspaceTopic";
    /// Archive (close) one open topic of a workspace on its host (forwardable):
    /// `ArchiveWorkspaceTopicRequest` → `ArchiveWorkspaceTopicReply`.
    pub const ARCHIVE_WORKSPACE_TOPIC: &str = "ArchiveWorkspaceTopic";
    /// Focus one open topic of a workspace on its host, updating `Bot.chatId`
    /// (forwardable): `FocusWorkspaceTopicRequest` → `FocusWorkspaceTopicReply`.
    pub const FOCUS_WORKSPACE_TOPIC: &str = "FocusWorkspaceTopic";
    /// Steer running `BotWork` on its host (forwardable, owner-only,
    /// `chat_content: true`; docs/design/work-v2.md §7):
    /// `SteerBotWorkRequest` → `SteerBotWorkReply`.
    /// Steer prose is delivered ONLY over the E2E-encrypted
    /// `SessionCommandPayload::Steer` channel on `BotWork::steer_target_chat_id()`,
    /// NEVER stored in plaintext on `BotWork` registry rows.
    pub const STEER_BOT_WORK: &str = "SteerBotWork";
    // Memory (docs/design/memory.md). Every engine holds every store (they
    // sync like chats), so none of these is forwarded.
    /// One memory tool call from a run's memory extension (unary,
    /// host-local): `{chatId, tool, args}` → `{text}`. The engine resolves
    /// which stores the chat sees and whether its writes are held.
    pub const MEMORY_TOOL: &str = "MemoryTool";
    /// One goal tool call (`goal_complete`, `goal_blocked`, `goal_wait`)
    /// from a run on this device (agent socket): `{chatId, tool, args}` →
    /// `{text, accepted}` (docs/design/commands.md §3.4).
    pub const GOAL_TOOL: &str = "GoalTool";
    /// One store as `MemoryView` frames (stream): `{scope}`.
    pub const WATCH_MEMORY: &str = "WatchMemory";
    /// One edit from the app (unary): `{scope, edit: MemoryEdit}` → `{text}`.
    pub const EDIT_MEMORY: &str = "EditMemory";
    /// Move root chats (with their child chats) to another project, on this
    /// or another device (stream of `ChatMigrationEvent`s). Answered by the
    /// chats' current host, which drives the destination with the calls
    /// below.
    pub const MIGRATE_CHATS: &str = "MigrateChats";
    /// Session migration, engine to engine: open a staging folder for the
    /// destination project.
    pub const BEGIN_CHAT_MIGRATION: &str = "BeginChatMigration";
    /// One base64 slice of a staged migration file.
    pub const WRITE_CHAT_MIGRATION_CHUNK: &str = "WriteChatMigrationChunk";
    /// Install the staged files and become the chats' host.
    pub const COMMIT_CHAT_MIGRATION: &str = "CommitChatMigration";
    /// Drop a migration's staging folder.
    pub const ABORT_CHAT_MIGRATION: &str = "AbortChatMigration";
    /// This device's place in the user's trust group (stream of
    /// `TrustStatus`): pairing state, members, "Only paired devices".
    pub const WATCH_DEVICE_TRUST: &str = "WatchDeviceTrust";
    /// Show a code for a new device to enter (this device must be paired).
    pub const START_DEVICE_PAIRING: &str = "StartDevicePairing";
    /// Add the device that entered the shown code.
    pub const APPROVE_DEVICE_PAIRING: &str = "ApproveDevicePairing";
    pub const CANCEL_DEVICE_PAIRING: &str = "CancelDevicePairing";
    /// Ask to join the group with a code shown on a paired device: `{code}`.
    pub const JOIN_DEVICE_GROUP: &str = "JoinDeviceGroup";
    /// Remove a device from the group: `{deviceId}`.
    pub const REMOVE_TRUSTED_DEVICE: &str = "RemoveTrustedDevice";
    /// "Only paired devices": `{enabled}`.
    pub const SET_REQUIRE_PAIRED_DEVICES: &str = "SetRequirePairedDevices";
    /// Make another paired device receive-only, or give it full control
    /// back: `{deviceId, receiveOnly}`.
    pub const SET_DEVICE_RECEIVE_ONLY: &str = "SetDeviceReceiveOnly";

    // ── end-to-end encryption (docs/design/e2e-chats.md §11) ──
    /// `EncryptionState` of this engine's key ring.
    pub const GET_ENCRYPTION_STATE: &str = "GetEncryptionState";
    /// Stream of `EncryptionState`: the current one, then one per change.
    pub const WATCH_ENCRYPTION_STATE: &str = "WatchEncryptionState";
    /// Turn on encryption: `{passphrase}` (mints the account key if none).
    pub const SET_UP_ENCRYPTION: &str = "SetUpEncryption";
    /// Open the keys with the recovery passphrase: `{passphrase}`.
    pub const UNLOCK_ENCRYPTION: &str = "UnlockEncryption";
    /// New recovery passphrase: `{passphrase}`.
    pub const CHANGE_RECOVERY_PASSPHRASE: &str = "ChangeRecoveryPassphrase";
    /// Mint the next account-key version now.
    pub const ROTATE_KEYS: &str = "RotateKeys";
    /// Let a receive-only member read encrypted chats: `{deviceId}`.
    pub const ALLOW_DEVICE_KEY: &str = "AllowDeviceKey";
    /// The account's default for new chats: `{encrypted}`.
    pub const SET_NEW_CHATS_ENCRYPTED: &str = "SetNewChatsEncrypted";
    /// `ChatEncryption` of `{chatId}` as its host knows it.
    pub const GET_CHAT_ENCRYPTION: &str = "GetChatEncryption";

    // ── Computer Use v1 (docs/design/computer-use.md) ──
    // Strictly local-desktop only: never forwarded over device-room relay.
    /// One Computer Use tool call (`desktop_windows`, `desktop_inspect_ui`,
    /// `desktop_screenshot`, `desktop_act`) from a local agent run (`agent.sock`):
    /// `{chatId, tool, args?, toolCallId?}` → `{text, images?, isError?}`.
    pub const DESKTOP_TOOL: &str = "DesktopTool";
    /// Device-local Computer Use settings (`ComputerUseSettings`).
    pub const GET_COMPUTER_USE_SETTINGS: &str = "GetComputerUseSettings";
    /// Persist device-local Computer Use settings (`ComputerUseSettings`).
    pub const SET_COMPUTER_USE_SETTINGS: &str = "SetComputerUseSettings";
    /// Platform eligibility, macOS TCC states, and active lock holder (`ComputerUseStatus`).
    pub const GET_COMPUTER_USE_STATUS: &str = "GetComputerUseStatus";
    /// Open a macOS System Settings privacy pane (`{pane: "accessibility" | "screen_recording"}`).
    pub const OPEN_COMPUTER_USE_SYSTEM_SETTINGS: &str = "OpenComputerUseSystemSettings";
    /// Immediately abort and release active desktop control (`{chatId?}` → `StopDesktopControlReply`).
    pub const STOP_DESKTOP_CONTROL: &str = "StopDesktopControl";
    /// Bring the occluded target app of an active Computer Use pause card to front for the local user
    /// without dismissing or resolving the pause wait (`{chatId, requestId}` → `PresentDesktopPauseWindowReply`).
    pub const PRESENT_DESKTOP_PAUSE_WINDOW: &str = "PresentDesktopPauseWindow";

    /// How one method is answered and routed. The engine derives its routing
    /// predicates from [`SPECS`], so adding a method means adding its constant
    /// above and one entry there.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct MethodSpec {
        pub name: &'static str,
        /// Replies with a stream of items instead of one value.
        pub stream: bool,
        /// Honors `targetDeviceId`: the engine relays the call to that device
        /// instead of answering it locally.
        pub forwardable: bool,
        /// Served by the auth-only surface, which answers before a workspace
        /// profile is open (and by the full engine through it).
        pub auth: bool,
        /// Carries credentials or server configuration, so it may only be
        /// relayed over an HTTPS/WSS (or loopback development) link.
        pub credentials: bool,
        /// Answered only for this device's own viewports and CLI: the relay
        /// refuses it, so no other device can change it remotely.
        pub local: bool,
        /// Carries the content of a chat (its transcript, registry text,
        /// attachments, tool output): the relay refuses it on a link that
        /// isn't a Noise session when the chat it names is end-to-end
        /// encrypted, and, naming none, when encrypted chats exist
        /// (docs/design/e2e-chats.md §10.3). Every method is classified:
        /// this or [`NOT_CHAT_CONTENT`].
        pub chat_content: bool,
        /// Relayed only inside a Noise session (the encryption RPCs).
        pub noise_only: bool,
    }

    impl MethodSpec {
        const fn unary(name: &'static str) -> Self {
            Self {
                name,
                stream: false,
                forwardable: false,
                auth: false,
                credentials: false,
                local: false,
                chat_content: false,
                noise_only: false,
            }
        }

        const fn stream(name: &'static str) -> Self {
            Self {
                stream: true,
                ..Self::unary(name)
            }
        }

        const fn forwardable(self) -> Self {
            Self {
                forwardable: true,
                ..self
            }
        }

        const fn auth(self) -> Self {
            Self { auth: true, ..self }
        }

        const fn credentials(self) -> Self {
            Self {
                credentials: true,
                ..self
            }
        }

        const fn local(self) -> Self {
            Self {
                local: true,
                ..self
            }
        }

        const fn chat_content(self) -> Self {
            Self {
                chat_content: true,
                ..self
            }
        }

        const fn noise_only(self) -> Self {
            Self {
                noise_only: true,
                chat_content: true,
                ..self
            }
        }
    }

    /// Every method, in declaration order.
    pub const SPECS: &[MethodSpec] = &[
        MethodSpec::unary(LIST_HARNESSES).forwardable(),
        MethodSpec::unary(SET_HARNESS_ENABLED).forwardable(),
        MethodSpec::unary(GET_ANTIGRAVITY_STATUS).forwardable(),
        MethodSpec::unary(SET_ANTIGRAVITY_ENABLED).forwardable(),
        MethodSpec::unary(CONNECT_ANTIGRAVITY).forwardable(),
        MethodSpec::unary(DISCONNECT_ANTIGRAVITY).forwardable(),
        MethodSpec::unary(ANTIGRAVITY_SIGN_IN).forwardable(),
        MethodSpec::unary(ANTIGRAVITY_SIGN_OUT).forwardable(),
        MethodSpec::unary(LIST_PI_PACKAGES).forwardable(),
        MethodSpec::unary(INSTALL_PI).forwardable(),
        MethodSpec::unary(INSTALL_PI_PACKAGE).forwardable(),
        MethodSpec::unary(SET_PI_PACKAGE_ENABLED).forwardable(),
        MethodSpec::unary(PI_RUNTIME_STATUS).forwardable(),
        MethodSpec::unary(LIST_PI_SUBAGENTS).forwardable(),
        MethodSpec::unary(SAVE_PI_SUBAGENT).forwardable(),
        MethodSpec::unary(DELETE_PI_SUBAGENT).forwardable(),
        MethodSpec::unary(GET_PI_TRANSLATION_SETTINGS).forwardable(),
        MethodSpec::unary(SET_PI_TRANSLATION_SETTINGS).forwardable(),
        MethodSpec::unary(DETECT_PI_LANGUAGE).forwardable(),
        MethodSpec::unary(GET_PI_PERMISSION_SETTINGS).forwardable(),
        MethodSpec::unary(SET_PI_PERMISSION_SETTINGS).forwardable(),
        MethodSpec::unary(LIST_PI_PROVIDERS).forwardable(),
        MethodSpec::unary(SAVE_PI_PROVIDER)
            .forwardable()
            .credentials(),
        MethodSpec::unary(REFRESH_PI_PROVIDER).forwardable(),
        MethodSpec::unary(LOGOUT_PI_PROVIDER).forwardable(),
        MethodSpec::unary(REMOVE_PI_PROVIDER).forwardable(),
        MethodSpec::unary(BEGIN_PI_PROVIDER_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::unary(PI_PROVIDER_LOGIN_STATUS)
            .forwardable()
            .credentials(),
        MethodSpec::unary(COMPLETE_PI_PROVIDER_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::unary(CANCEL_PI_PROVIDER_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::stream(PI_UPDATE_STATUS).forwardable(),
        MethodSpec::unary(CHECK_PI_UPDATE).forwardable(),
        MethodSpec::unary(APPLY_PI_UPDATES).forwardable(),
        MethodSpec::unary(LIST_MCP_SERVERS).forwardable(),
        MethodSpec::unary(ADD_MCP_SERVERS)
            .forwardable()
            .credentials(),
        MethodSpec::unary(REMOVE_MCP_SERVER)
            .forwardable()
            .credentials(),
        MethodSpec::unary(SET_MCP_SERVER_ENABLED).forwardable(),
        MethodSpec::unary(START_MCP_AUTH).forwardable(),
        MethodSpec::unary(BEGIN_MCP_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::unary(MCP_LOGIN_STATUS)
            .forwardable()
            .credentials(),
        MethodSpec::unary(COMPLETE_MCP_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::unary(CANCEL_MCP_LOGIN)
            .forwardable()
            .credentials(),
        MethodSpec::unary(LOGOUT_MCP_SERVER).forwardable(),
        MethodSpec::unary(LIST_MODELS).forwardable(),
        MethodSpec::unary(GET_TITLE_MODEL_SETTINGS).forwardable(),
        MethodSpec::unary(SET_TITLE_MODEL_SETTINGS).forwardable(),
        MethodSpec::unary(GET_CONTEXT_RECOVERY_SETTINGS).forwardable(),
        MethodSpec::unary(SET_CONTEXT_RECOVERY_SETTINGS).forwardable(),
        MethodSpec::unary(GET_WEB_SEARCH_FALLBACK).forwardable(),
        MethodSpec::unary(SET_WEB_SEARCH_FALLBACK).forwardable(),
        MethodSpec::unary(GET_APPEND_SYSTEM_PROMPT).forwardable(),
        MethodSpec::unary(SET_APPEND_SYSTEM_PROMPT).forwardable(),
        MethodSpec::unary(LIST_COMMANDS).forwardable(),
        // Read from the chat's Pi session, which lives on its host.
        MethodSpec::unary(PI_SESSION_MODES).forwardable(),
        // The chat's driver lives on its host.
        MethodSpec::unary(SET_CHAT_FAST_MODE).forwardable(),
        // A chat's goal lives on its host (its doc, its runs).
        MethodSpec::unary(SET_CHAT_GOAL)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(NOTE_COMPOSING).forwardable(),
        MethodSpec::stream(WATCH_CHAT_GOAL)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(GET_GOAL_SETTINGS).forwardable(),
        MethodSpec::unary(SET_GOAL_SETTINGS).forwardable(),
        // Custom commands are registry rows (any device writes them); the
        // files are a device's own.
        MethodSpec::unary(LIST_CUSTOM_COMMANDS).forwardable(),
        MethodSpec::unary(SAVE_CUSTOM_COMMAND).forwardable(),
        MethodSpec::unary(DELETE_CUSTOM_COMMAND).forwardable(),
        MethodSpec::unary(LIST_COMMAND_FILES).forwardable(),
        MethodSpec::unary(QUEUE_COMMAND)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(RETRY_COMMAND)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(DISMISS_COMMAND)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(FAIL_UPLOADS).forwardable(),
        MethodSpec::stream(WATCH_DOC_MESSAGES)
            .forwardable()
            .chat_content(),
        MethodSpec::stream(WATCH_DOC_COMMANDS)
            .forwardable()
            .chat_content(),
        MethodSpec::stream(WATCH_PLAN_BODY)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(PROBE_SYNC),
        MethodSpec::unary(NOTIFICATION_ACTIVITY).auth(),
        MethodSpec::unary(SYNC_STATUS),
        MethodSpec::stream(WATCH_CHATS).chat_content(),
        MethodSpec::stream(WATCH_DEVICES),
        MethodSpec::stream(WATCH_SESSIONS).chat_content(),
        MethodSpec::stream(WATCH_SPACES),
        MethodSpec::unary(MUTATE).chat_content(),
        MethodSpec::unary(ENGINE_INFO),
        MethodSpec::unary(ENGINE_READY),
        MethodSpec::unary(STOP_ENGINE),
        MethodSpec::stream(AUTH_STATUS).auth(),
        MethodSpec::unary(SIGN_IN).auth(),
        MethodSpec::unary(SIGN_IN_HEADLESS).auth(),
        MethodSpec::unary(COMPLETE_SIGN_IN).auth(),
        MethodSpec::unary(SIGN_OUT).auth(),
        MethodSpec::unary(LIST_ORGS).auth(),
        MethodSpec::unary(CREATE_ORG).auth(),
        MethodSpec::unary(SELECT_ORG).auth(),
        MethodSpec::unary(LOCAL_IMPORT_STATUS),
        MethodSpec::stream(IMPORT_LOCAL_WORKSPACE).chat_content(),
        // Repos/worktrees/folders are device-local filesystem state.
        MethodSpec::unary(LIST_REPOS).forwardable(),
        MethodSpec::unary(ADD_REPO).forwardable(),
        MethodSpec::unary(CLONE_REPO).forwardable(),
        MethodSpec::unary(CREATE_REPO).forwardable(),
        MethodSpec::unary(LIST_BRANCHES).forwardable(),
        MethodSpec::unary(LIST_REFS).forwardable(),
        MethodSpec::unary(LIST_GIT_HISTORY).forwardable(),
        MethodSpec::unary(FETCH_ALL).forwardable(),
        MethodSpec::unary(SWITCH_REF).forwardable(),
        MethodSpec::unary(LIST_FOLDERS).forwardable(),
        MethodSpec::unary(SEARCH_FILES).forwardable(),
        MethodSpec::unary(SEARCH_GITHUB_ISSUES).forwardable(),
        MethodSpec::unary(GET_GITHUB_ISSUE).forwardable(),
        MethodSpec::unary(RESOLVE_GIT_REF).forwardable(),
        // GitHub logins are per-device, like agent CLI logins.
        MethodSpec::unary(GITHUB_ACCOUNT_STATUS).forwardable(),
        MethodSpec::unary(START_GITHUB_LOGIN).forwardable(),
        MethodSpec::unary(POLL_GITHUB_LOGIN).forwardable(),
        MethodSpec::unary(CANCEL_GITHUB_LOGIN).forwardable(),
        MethodSpec::unary(SIGN_OUT_GITHUB).forwardable(),
        MethodSpec::unary(LIST_CHAT_FILE_ROOTS).forwardable(),
        MethodSpec::unary(GRANT_CHAT_READ_ROOT).forwardable(),
        MethodSpec::unary(LIST_WORKSPACE_FILES).forwardable(),
        MethodSpec::unary(READ_WORKSPACE_FILE).forwardable(),
        MethodSpec::unary(WRITE_WORKSPACE_FILE).forwardable(),
        MethodSpec::unary(READ_WORKSPACE_FILE_CHUNK).forwardable(),
        MethodSpec::unary(CREATE_WORKSPACE_ENTRY).forwardable(),
        MethodSpec::unary(WRITE_WORKSPACE_FILE_CHUNK).forwardable(),
        MethodSpec::unary(MOVE_WORKSPACE_ENTRY).forwardable(),
        MethodSpec::unary(COPY_WORKSPACE_ENTRY).forwardable(),
        MethodSpec::unary(DELETE_WORKSPACE_ENTRY).forwardable(),
        MethodSpec::unary(CREATE_WORKTREE).forwardable(),
        MethodSpec::unary(DELETE_WORKTREE).forwardable(),
        MethodSpec::unary(CREATE_SCRATCH_DIR).forwardable(),
        MethodSpec::unary(DELETE_SCRATCH_DIR).forwardable(),
        // Terminals live on the chat's host device.
        MethodSpec::unary(OPEN_TERMINAL).forwardable(),
        MethodSpec::stream(SUBSCRIBE_TERMINAL).forwardable(),
        MethodSpec::unary(WRITE_TERMINAL).forwardable(),
        MethodSpec::unary(RESIZE_TERMINAL).forwardable(),
        MethodSpec::unary(CLOSE_TERMINAL).forwardable(),
        // Checkout diffs are produced on the device holding the checkout.
        MethodSpec::stream(WATCH_CHECKOUT_DIFFS).forwardable(),
        MethodSpec::unary(GET_CHECKOUT_DIFF).forwardable(),
        MethodSpec::unary(GET_CHECKOUT_FILE_DIFF_TEXT).forwardable(),
        // Uploads/attachments target the chat's host device (the agent reads
        // the committed file from that device's disk).
        MethodSpec::unary(UPLOAD_CHUNK).forwardable().chat_content(),
        MethodSpec::unary(UPLOAD_COMMIT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(READ_ATTACHMENT_CHUNK)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(FETCH_TOOL_BLOB).chat_content(),
        // Updates report/apply on the device whose binary they concern.
        MethodSpec::stream(UPDATE_STATUS).forwardable(),
        MethodSpec::unary(CHECK_UPDATE).forwardable(),
        MethodSpec::unary(UPDATE_ON_ACTIVATION).forwardable(),
        MethodSpec::unary(APPLY_UPDATE).forwardable(),
        MethodSpec::unary(START_SUBAGENT).chat_content(),
        MethodSpec::stream(WATCH_AGENT_EVENTS).chat_content(),
        // Side Chats are owned by the parent chat's host device.
        MethodSpec::unary(START_SIDE_CHAT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(SEND_SIDE_CHAT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(INTERRUPT_SIDE_CHAT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(RESPOND_SIDE_CHAT_INPUT)
            .forwardable()
            .chat_content(),
        MethodSpec::stream(WATCH_SIDE_CHAT_STATUS)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(PROMOTE_SIDE_CHAT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(DISPOSE_SIDE_CHAT)
            .forwardable()
            .chat_content(),
        // Session Forks are owned by the source chat's host device (the Pi
        // session store lives there); a rewind rewrites the same chat's Pi
        // session there too.
        MethodSpec::unary(FORK_SESSION).forwardable().chat_content(),
        MethodSpec::unary(REWIND_SESSION)
            .forwardable()
            .chat_content(),
        // A bot is created on its host; its tools answer only there.
        MethodSpec::unary(CREATE_BOT).forwardable(),
        MethodSpec::unary(MIGRATE_BOT).forwardable().chat_content(),
        MethodSpec::stream(WATCH_BOTS).chat_content(),
        MethodSpec::stream(WATCH_BOT_RECORDS).chat_content(),
        MethodSpec::unary(CREATE_BOT_INVITE).forwardable(),
        MethodSpec::unary(REDEEM_BOT_INVITE).forwardable(),
        MethodSpec::unary(BOT_TOOL).chat_content(),
        // A workspace's topics are read and cut on its host.
        MethodSpec::unary(SEARCH_WORKSPACE_HISTORY)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(GET_TOPIC_DIGEST)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(PREVIEW_TOPIC_CUT)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(OPEN_WORKSPACE_TOPIC)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(ARCHIVE_WORKSPACE_TOPIC)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(FOCUS_WORKSPACE_TOPIC)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(STEER_BOT_WORK)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(OWNER_WORDS).chat_content(),
        MethodSpec::unary(PERMISSION_LEVEL),
        MethodSpec::unary(MEMORY_TOOL).chat_content(),
        MethodSpec::unary(GOAL_TOOL).chat_content(),
        MethodSpec::stream(WATCH_MEMORY).chat_content(),
        MethodSpec::unary(EDIT_MEMORY).chat_content(),
        // A migration runs on the chats' current host; the staging calls
        // land on the destination project's device.
        MethodSpec::stream(MIGRATE_CHATS)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(BEGIN_CHAT_MIGRATION)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(WRITE_CHAT_MIGRATION_CHUNK)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(COMMIT_CHAT_MIGRATION)
            .forwardable()
            .chat_content(),
        MethodSpec::unary(ABORT_CHAT_MIGRATION)
            .forwardable()
            .chat_content(),
        // Device trust signs with this device's keys and gates the relay
        // itself: never changed by another device.
        MethodSpec::stream(WATCH_DEVICE_TRUST).local(),
        MethodSpec::unary(START_DEVICE_PAIRING).local(),
        MethodSpec::unary(APPROVE_DEVICE_PAIRING).local(),
        MethodSpec::unary(CANCEL_DEVICE_PAIRING).local(),
        MethodSpec::unary(JOIN_DEVICE_GROUP).local(),
        MethodSpec::unary(REMOVE_TRUSTED_DEVICE).local(),
        MethodSpec::unary(SET_REQUIRE_PAIRED_DEVICES).local(),
        MethodSpec::unary(SET_DEVICE_RECEIVE_ONLY).local(),
        // End-to-end encryption: keys and passphrases, only inside Noise.
        MethodSpec::unary(GET_ENCRYPTION_STATE)
            .forwardable()
            .noise_only(),
        MethodSpec::stream(WATCH_ENCRYPTION_STATE)
            .forwardable()
            .noise_only(),
        MethodSpec::unary(SET_UP_ENCRYPTION)
            .forwardable()
            .credentials()
            .noise_only(),
        MethodSpec::unary(UNLOCK_ENCRYPTION)
            .forwardable()
            .credentials()
            .noise_only(),
        MethodSpec::unary(CHANGE_RECOVERY_PASSPHRASE)
            .forwardable()
            .credentials()
            .noise_only(),
        MethodSpec::unary(ROTATE_KEYS).forwardable().noise_only(),
        MethodSpec::unary(ALLOW_DEVICE_KEY)
            .forwardable()
            .noise_only(),
        MethodSpec::unary(SET_NEW_CHATS_ENCRYPTED)
            .forwardable()
            .noise_only(),
        MethodSpec::unary(GET_CHAT_ENCRYPTION)
            .forwardable()
            .noise_only(),
        // Computer Use v1: strictly local macOS desktop host only (never relayed).
        MethodSpec::unary(DESKTOP_TOOL).local().chat_content(),
        MethodSpec::unary(GET_COMPUTER_USE_SETTINGS).local(),
        MethodSpec::unary(SET_COMPUTER_USE_SETTINGS).local(),
        MethodSpec::unary(GET_COMPUTER_USE_STATUS).local(),
        MethodSpec::unary(OPEN_COMPUTER_USE_SYSTEM_SETTINGS).local(),
        MethodSpec::unary(STOP_DESKTOP_CONTROL).local(),
        MethodSpec::unary(PRESENT_DESKTOP_PAUSE_WINDOW).local(),
    ];

    /// Methods that carry no chat content: device-local files, terminals and
    /// git (not chats, §10.3), settings, logins, updates, the device group.
    /// With [`MethodSpec::chat_content`] this classifies every method: a new
    /// one fails `every_method_is_classified_for_encrypted_chats` until it
    /// is listed in one or the other.
    pub const NOT_CHAT_CONTENT: &[&str] = &[
        LIST_HARNESSES,
        SET_HARNESS_ENABLED,
        GET_ANTIGRAVITY_STATUS,
        SET_ANTIGRAVITY_ENABLED,
        CONNECT_ANTIGRAVITY,
        DISCONNECT_ANTIGRAVITY,
        ANTIGRAVITY_SIGN_IN,
        ANTIGRAVITY_SIGN_OUT,
        LIST_PI_PACKAGES,
        INSTALL_PI,
        INSTALL_PI_PACKAGE,
        SET_PI_PACKAGE_ENABLED,
        PI_RUNTIME_STATUS,
        LIST_PI_SUBAGENTS,
        SAVE_PI_SUBAGENT,
        DELETE_PI_SUBAGENT,
        GET_PI_TRANSLATION_SETTINGS,
        SET_PI_TRANSLATION_SETTINGS,
        DETECT_PI_LANGUAGE,
        PERMISSION_LEVEL,
        GET_PI_PERMISSION_SETTINGS,
        SET_PI_PERMISSION_SETTINGS,
        LIST_PI_PROVIDERS,
        SAVE_PI_PROVIDER,
        REFRESH_PI_PROVIDER,
        LOGOUT_PI_PROVIDER,
        REMOVE_PI_PROVIDER,
        BEGIN_PI_PROVIDER_LOGIN,
        PI_PROVIDER_LOGIN_STATUS,
        COMPLETE_PI_PROVIDER_LOGIN,
        CANCEL_PI_PROVIDER_LOGIN,
        PI_UPDATE_STATUS,
        CHECK_PI_UPDATE,
        APPLY_PI_UPDATES,
        LIST_MCP_SERVERS,
        ADD_MCP_SERVERS,
        REMOVE_MCP_SERVER,
        SET_MCP_SERVER_ENABLED,
        START_MCP_AUTH,
        BEGIN_MCP_LOGIN,
        MCP_LOGIN_STATUS,
        COMPLETE_MCP_LOGIN,
        CANCEL_MCP_LOGIN,
        LOGOUT_MCP_SERVER,
        LIST_MODELS,
        GET_TITLE_MODEL_SETTINGS,
        SET_TITLE_MODEL_SETTINGS,
        GET_CONTEXT_RECOVERY_SETTINGS,
        SET_CONTEXT_RECOVERY_SETTINGS,
        GET_WEB_SEARCH_FALLBACK,
        GET_APPEND_SYSTEM_PROMPT,
        SET_APPEND_SYSTEM_PROMPT,
        SET_WEB_SEARCH_FALLBACK,
        LIST_COMMANDS,
        PI_SESSION_MODES,
        SET_CHAT_FAST_MODE,
        NOTE_COMPOSING,
        GET_GOAL_SETTINGS,
        SET_GOAL_SETTINGS,
        LIST_CUSTOM_COMMANDS,
        SAVE_CUSTOM_COMMAND,
        DELETE_CUSTOM_COMMAND,
        LIST_COMMAND_FILES,
        FAIL_UPLOADS,
        PROBE_SYNC,
        NOTIFICATION_ACTIVITY,
        SYNC_STATUS,
        WATCH_DEVICES,
        WATCH_SPACES,
        ENGINE_INFO,
        ENGINE_READY,
        STOP_ENGINE,
        AUTH_STATUS,
        SIGN_IN,
        SIGN_IN_HEADLESS,
        COMPLETE_SIGN_IN,
        SIGN_OUT,
        LIST_ORGS,
        CREATE_ORG,
        SELECT_ORG,
        LOCAL_IMPORT_STATUS,
        LIST_REPOS,
        ADD_REPO,
        CLONE_REPO,
        CREATE_REPO,
        LIST_BRANCHES,
        LIST_REFS,
        LIST_GIT_HISTORY,
        FETCH_ALL,
        SWITCH_REF,
        LIST_FOLDERS,
        SEARCH_FILES,
        SEARCH_GITHUB_ISSUES,
        GET_GITHUB_ISSUE,
        RESOLVE_GIT_REF,
        GITHUB_ACCOUNT_STATUS,
        START_GITHUB_LOGIN,
        POLL_GITHUB_LOGIN,
        CANCEL_GITHUB_LOGIN,
        SIGN_OUT_GITHUB,
        LIST_CHAT_FILE_ROOTS,
        GRANT_CHAT_READ_ROOT,
        LIST_WORKSPACE_FILES,
        READ_WORKSPACE_FILE,
        WRITE_WORKSPACE_FILE,
        READ_WORKSPACE_FILE_CHUNK,
        CREATE_WORKSPACE_ENTRY,
        WRITE_WORKSPACE_FILE_CHUNK,
        MOVE_WORKSPACE_ENTRY,
        COPY_WORKSPACE_ENTRY,
        DELETE_WORKSPACE_ENTRY,
        CREATE_WORKTREE,
        DELETE_WORKTREE,
        CREATE_SCRATCH_DIR,
        DELETE_SCRATCH_DIR,
        OPEN_TERMINAL,
        SUBSCRIBE_TERMINAL,
        WRITE_TERMINAL,
        RESIZE_TERMINAL,
        CLOSE_TERMINAL,
        WATCH_CHECKOUT_DIFFS,
        GET_CHECKOUT_DIFF,
        GET_CHECKOUT_FILE_DIFF_TEXT,
        UPDATE_STATUS,
        CHECK_UPDATE,
        UPDATE_ON_ACTIVATION,
        APPLY_UPDATE,
        CREATE_BOT,
        CREATE_BOT_INVITE,
        REDEEM_BOT_INVITE,
        WATCH_DEVICE_TRUST,
        START_DEVICE_PAIRING,
        APPROVE_DEVICE_PAIRING,
        CANCEL_DEVICE_PAIRING,
        JOIN_DEVICE_GROUP,
        REMOVE_TRUSTED_DEVICE,
        SET_REQUIRE_PAIRED_DEVICES,
        SET_DEVICE_RECEIVE_ONLY,
        GET_COMPUTER_USE_SETTINGS,
        SET_COMPUTER_USE_SETTINGS,
        GET_COMPUTER_USE_STATUS,
        OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
        STOP_DESKTOP_CONTROL,
        PRESENT_DESKTOP_PAUSE_WINDOW,
    ];

    /// The spec for `name`, or `None` for an unknown method.
    pub fn spec(name: &str) -> Option<&'static MethodSpec> {
        SPECS.iter().find(|spec| spec.name == name)
    }

    #[cfg(test)]
    mod tests {
        use super::{SPECS, spec};

        /// The method constants as declared in this module's source.
        fn declared_methods() -> Vec<String> {
            let source = include_str!("lib.rs");
            let start = source.find("pub mod methods {").unwrap();
            let end = source[start..].find("pub struct MethodSpec").unwrap() + start;
            source[start..end]
                .lines()
                .filter_map(|line| {
                    let rest = line.trim().strip_prefix("pub const ")?;
                    let (_, value) = rest.split_once(": &str = \"")?;
                    Some(value.strip_suffix("\";")?.to_string())
                })
                .collect()
        }

        #[test]
        fn every_method_constant_has_exactly_one_spec() {
            let declared = declared_methods();
            assert!(
                declared.len() > 100,
                "the source scan found {}",
                declared.len()
            );
            for name in &declared {
                let count = SPECS.iter().filter(|spec| spec.name == name).count();
                assert_eq!(count, 1, "{name} must have exactly one spec");
            }
            for spec in SPECS {
                assert!(
                    declared.iter().any(|name| name == spec.name),
                    "{} has a spec but no constant",
                    spec.name
                );
            }
            assert_eq!(SPECS.len(), declared.len());
            assert!(spec("NoSuchMethod").is_none());
        }

        #[test]
        fn every_method_is_classified_for_encrypted_chats() {
            for spec in SPECS {
                let plain = super::NOT_CHAT_CONTENT.contains(&spec.name);
                assert!(
                    spec.chat_content != plain,
                    "{}: classify it as chat content or list it in NOT_CHAT_CONTENT",
                    spec.name
                );
            }
            for name in super::NOT_CHAT_CONTENT {
                assert!(spec(name).is_some(), "{name} is not a method");
            }
            for name in [
                "WatchDocMessages",
                "FetchToolBlob",
                "GetTopicDigest",
                "SearchWorkspaceHistory",
                "OpenWorkspaceTopic",
                "ArchiveWorkspaceTopic",
                "FocusWorkspaceTopic",
                "SteerBotWork",
                "UploadChunk",
                "UploadCommit",
                "StartSideChat",
            ] {
                assert!(spec(name).unwrap().chat_content, "{name}");
            }
            for name in ["OpenTerminal", "ReadWorkspaceFile", "ListGitHistory"] {
                assert!(!spec(name).unwrap().chat_content, "{name}");
            }
        }

        #[test]
        fn routing_flags_are_consistent() {
            for spec in SPECS {
                assert!(
                    !spec.credentials || spec.forwardable,
                    "{}: only relayed methods need a credential transport",
                    spec.name
                );
                assert!(
                    !(spec.auth && spec.forwardable),
                    "{}: auth methods answer for the local engine only",
                    spec.name
                );
                assert!(
                    !(spec.local && spec.forwardable),
                    "{}: local methods are never relayed",
                    spec.name
                );
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("bad params: {0}")]
    BadParams(String),
    #[error("{0}")]
    Failed(String),
    #[error("transport: {0}")]
    Transport(String),
    #[error("connection closed")]
    Closed,
}

/// A client-originated frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientFrame {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel: bool,
}

/// A server-originated frame. Exactly one of `ok` / `err` / `item` / `done` is meaningful.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerFrame {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

/// What a service returns for one invocation.
pub enum RpcReply {
    /// Unary response — sent as `{id, ok}`.
    Value(serde_json::Value),
    /// Stream — each item sent as `{id, item}`, then `{id, done: true}` when it ends.
    Stream(BoxStream<'static, serde_json::Value>),
}

impl RpcReply {
    /// Serialize a value into a unary reply.
    pub fn value<T: Serialize>(value: &T) -> Result<Self, RpcError> {
        serde_json::to_value(value)
            .map(RpcReply::Value)
            .map_err(|e| RpcError::Failed(format!("serialize response: {e}")))
    }

    /// The `{"ok": true}` acknowledgement.
    pub fn ok() -> Result<Self, RpcError> {
        Ok(RpcReply::Value(serde_json::json!({ "ok": true })))
    }
}

/// Server-side dispatch: one implementation serves every transport.
#[async_trait]
pub trait RpcService: Send + Sync + 'static {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError>;
}

tokio::task_local! {
    /// Set while a relayed call that arrived on a plaintext (non-Noise)
    /// device-room link runs.
    static PLAINTEXT_LINK: ();
}

/// Whether the current call came over a device-room link that isn't a
/// Noise session (an unpaired client with "Only paired devices" off). The
/// engine refuses encrypted chats' content on such a link
/// ([`methods::MethodSpec::chat_content`]).
pub fn on_plaintext_link() -> bool {
    PLAINTEXT_LINK.try_with(|_| ()).is_ok()
}

/// The service a plaintext device-room conn reaches: `inner`, with the
/// call marked ([`on_plaintext_link`]). Public for the engine's tests of
/// what such a link may reach.
pub struct PlaintextLink(pub std::sync::Arc<dyn RpcService>);

#[async_trait]
impl RpcService for PlaintextLink {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        PLAINTEXT_LINK
            .scope((), self.0.handle(method, params))
            .await
    }
}

/// Deserialize typed params out of the envelope's `params` value.
pub fn parse_params<T: serde::de::DeserializeOwned>(
    params: serde_json::Value,
) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|e| RpcError::BadParams(e.to_string()))
}

/// Spawn an in-memory server for `service` and return a connected client.
/// Same envelopes, same dispatch loop as the WebSocket path — the in-process UI
/// transport (ARCHITECTURE §1 "zero serialization shortcuts").
pub fn memory_client(service: Arc<dyn RpcService>) -> RpcClient {
    let (client_out, server_in) = tokio::sync::mpsc::channel::<String>(256);
    let (server_out, client_in) = tokio::sync::mpsc::channel::<String>(256);
    tokio::spawn(serve_connection(service, server_out, server_in));
    RpcClient::new(client_out, client_in)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    struct TestService;

    #[async_trait]
    impl RpcService for TestService {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                "Echo" => Ok(RpcReply::Value(params)),
                "Count" => {
                    let n = params.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
                    Ok(RpcReply::Stream(
                        futures::stream::iter((0..n).map(|i| serde_json::json!(i))).boxed(),
                    ))
                }
                "Never" => Ok(RpcReply::Stream(futures::stream::pending().boxed())),
                "Boom" => Err(RpcError::Failed("boom".into())),
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    #[tokio::test]
    async fn memory_call_stream_and_error() {
        let client = memory_client(Arc::new(TestService));

        let echoed = client
            .call("Echo", serde_json::json!({"x": 1}))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!({"x": 1}));

        let mut items = client
            .subscribe("Count", serde_json::json!({"n": 3}))
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Some(v) = items.recv().await {
            seen.push(v);
        }
        assert_eq!(
            seen,
            vec![
                serde_json::json!(0),
                serde_json::json!(1),
                serde_json::json!(2)
            ]
        );

        let err = client
            .call("Boom", serde_json::Value::Null)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Failed(m) if m == "boom"));
    }

    #[tokio::test]
    async fn a_closed_connection_is_redialed_for_the_next_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // A connection whose far end this test holds, and so can drop.
        let (out_tx, out_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel::<String>(8);
        let dials = Arc::new(AtomicUsize::new(0));
        let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (counted, engine_up) = (dials.clone(), up.clone());
        let client = RpcClient::new(out_tx, in_rx).with_redial(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let up = engine_up.load(Ordering::SeqCst);
            Box::pin(async move {
                if up {
                    Ok(memory_client(Arc::new(TestService)))
                } else {
                    Err(RpcError::Transport("nothing listening".into()))
                }
            })
        }));
        let mut stream = client
            .subscribe("Never", serde_json::Value::Null)
            .await
            .unwrap();
        assert_eq!(
            dials.load(Ordering::SeqCst),
            0,
            "an open connection is kept"
        );

        // The engine goes away: the stream ends, and while nothing answers
        // a request fails as closed.
        drop((out_rx, in_tx));
        assert_eq!(stream.recv().await, None);
        let down = client.call("Echo", serde_json::json!(1)).await;
        assert!(matches!(down, Err(RpcError::Closed)), "{down:?}");
        assert_eq!(dials.load(Ordering::SeqCst), 1);
        // A failed dial is not repeated at once by the next request.
        let down = client.subscribe("Count", serde_json::json!({"n": 1})).await;
        assert!(matches!(down, Err(RpcError::Closed)));
        assert_eq!(dials.load(Ordering::SeqCst), 1);

        // It is back: the next request dials and is answered, streams too,
        // and the new connection is kept.
        up.store(true, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let echoed = client.call("Echo", serde_json::json!("hi")).await.unwrap();
        assert_eq!(echoed, serde_json::json!("hi"));
        let mut items = client
            .subscribe("Count", serde_json::json!({"n": 2}))
            .await
            .unwrap();
        assert_eq!(items.recv().await, Some(serde_json::json!(0)));
        assert_eq!(items.recv().await, Some(serde_json::json!(1)));
        assert_eq!(items.recv().await, None);
        assert_eq!(dials.load(Ordering::SeqCst), 2);

        // A client with no way to dial stays closed.
        let (out_tx, out_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel::<String>(8);
        let plain = RpcClient::new(out_tx, in_rx);
        drop((out_rx, in_tx));
        let closed = plain.call("Echo", serde_json::json!(1)).await;
        assert!(matches!(closed, Err(RpcError::Closed)));
    }

    #[tokio::test]
    async fn websocket_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = cypher_env::ipc_socket(dir.path()).unwrap();
        let listener = LocalListener::bind(&path).await.unwrap();
        let server = tokio::spawn(listener.serve(Arc::new(TestService)));

        let client = connect_local(&path).await.unwrap();
        let echoed = client
            .call("Echo", serde_json::json!("hello"))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!("hello"));

        let mut items = client
            .subscribe("Count", serde_json::json!({"n": 2}))
            .await
            .unwrap();
        assert_eq!(items.recv().await, Some(serde_json::json!(0)));
        assert_eq!(items.recv().await, Some(serde_json::json!(1)));
        assert_eq!(items.recv().await, None);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn handshake_with_origin_header_is_rejected() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let dir = tempfile::tempdir().unwrap();
        let path = cypher_env::ipc_socket(dir.path()).unwrap();
        let listener = LocalListener::bind(&path).await.unwrap();
        let server = tokio::spawn(listener.serve(Arc::new(TestService)));

        // A browser page opening ws://127.0.0.1:{port} always sends Origin;
        // the server must refuse the handshake before serving any RPC.
        let mut req = "ws://localhost/ipc".into_client_request().unwrap();
        req.headers_mut()
            .insert("origin", "https://evil.example".parse().unwrap());
        req.headers_mut()
            .insert("sec-websocket-protocol", "cypher.rpc.v1".parse().unwrap());
        let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let result = tokio_tungstenite::client_async(req, stream).await;
        assert!(
            result.is_err(),
            "handshake carrying an Origin header must be rejected"
        );

        // A native viewport (no Origin) still connects and can call RPC — the
        // reject must not be a blanket denial.
        let client = connect_local(&path).await.unwrap();
        let echoed = client.call("Echo", serde_json::json!("ok")).await.unwrap();
        assert_eq!(echoed, serde_json::json!("ok"));
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn dropping_stream_receiver_cancels_server_side() {
        let client = memory_client(Arc::new(TestService));
        let items = client
            .subscribe("Never", serde_json::Value::Null)
            .await
            .unwrap();
        drop(items);
        // The next unary call still works — the dead stream didn't wedge the connection.
        let echoed = client.call("Echo", serde_json::json!(2)).await.unwrap();
        assert_eq!(echoed, serde_json::json!(2));
    }

    #[tokio::test]
    async fn parallel_topic_rpc_helpers_round_trip() {
        struct TopicStub;

        #[async_trait]
        impl RpcService for TopicStub {
            async fn handle(
                &self,
                method: &str,
                mut params: serde_json::Value,
            ) -> Result<RpcReply, RpcError> {
                let target = params
                    .as_object_mut()
                    .and_then(|o| o.remove("targetDeviceId"))
                    .and_then(|v| v.as_str().map(str::to_owned));
                match method {
                    methods::OPEN_WORKSPACE_TOPIC => {
                        let req: cypher_proto::OpenWorkspaceTopicRequest = parse_params(params)?;
                        assert_eq!(target.as_deref(), Some("host-1"));
                        let seg: cypher_proto::BotSegment =
                            serde_json::from_value(serde_json::json!({
                                "id": "c2",
                                "botId": req.bot_id,
                                "chatId": "c2",
                                "seq": 2,
                                "state": "open",
                                "openedAt": 123,
                                "title": req.title,
                            }))
                            .unwrap();
                        RpcReply::value(&cypher_proto::OpenWorkspaceTopicReply {
                            segment: seg,
                            chat_id: "c2".into(),
                            open_topic_count: 2,
                            soft_cap_warning: None,
                        })
                    }
                    methods::ARCHIVE_WORKSPACE_TOPIC => {
                        let req: cypher_proto::ArchiveWorkspaceTopicRequest = parse_params(params)?;
                        assert_eq!(target, None);
                        RpcReply::value(&cypher_proto::ArchiveWorkspaceTopicReply {
                            closed_chat_id: req.chat_id,
                            promoted_routine_ids: vec!["r1".into()],
                            primary_chat_id: Some("c1".into()),
                        })
                    }
                    methods::FOCUS_WORKSPACE_TOPIC => {
                        let req: cypher_proto::FocusWorkspaceTopicRequest = parse_params(params)?;
                        assert_eq!(target.as_deref(), Some("host-1"));
                        RpcReply::value(&cypher_proto::FocusWorkspaceTopicReply {
                            primary_chat_id: req.chat_id,
                        })
                    }
                    methods::STEER_BOT_WORK => {
                        let req: cypher_proto::SteerBotWorkRequest = parse_params(params)?;
                        assert_eq!(target.as_deref(), Some("host-1"));
                        assert_eq!(req.prompt, "Run unit tests only");
                        RpcReply::value(&cypher_proto::SteerBotWorkReply {
                            work_id: req.work_id,
                            target_chat_id: "sess-1".into(),
                            command_id: "cmd-1".into(),
                        })
                    }
                    other => Err(RpcError::UnknownMethod(other.into())),
                }
            }
        }

        let client = memory_client(Arc::new(TopicStub));
        let opened = client
            .open_workspace_topic(
                &cypher_proto::OpenWorkspaceTopicRequest {
                    bot_id: "b1".into(),
                    title: Some("Auth".into()),
                    prompt: Some("Audit login".into()),
                    ..Default::default()
                },
                Some("host-1"),
            )
            .await
            .unwrap();
        assert_eq!(opened.chat_id, "c2");
        assert_eq!(opened.open_topic_count, 2);
        assert_eq!(opened.segment.title.as_deref(), Some("Auth"));

        let archived = client
            .archive_workspace_topic(
                &cypher_proto::ArchiveWorkspaceTopicRequest {
                    bot_id: "b1".into(),
                    chat_id: "c2".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(archived.closed_chat_id, "c2");
        assert_eq!(archived.promoted_routine_ids, vec!["r1"]);
        assert_eq!(archived.primary_chat_id.as_deref(), Some("c1"));

        let focused = client
            .focus_workspace_topic(
                &cypher_proto::FocusWorkspaceTopicRequest {
                    bot_id: "b1".into(),
                    chat_id: "c1".into(),
                },
                Some("host-1"),
            )
            .await
            .unwrap();
        assert_eq!(focused.primary_chat_id, "c1");

        let steered = client
            .steer_bot_work(
                &cypher_proto::SteerBotWorkRequest {
                    work_id: "w1".into(),
                    prompt: "Run unit tests only".into(),
                    message_id: Some("msg-1".into()),
                },
                Some("host-1"),
            )
            .await
            .unwrap();
        assert_eq!(steered.work_id, "w1");
        assert_eq!(steered.target_chat_id, "sess-1");
        assert_eq!(steered.command_id, "cmd-1");

        for method in [
            methods::OPEN_WORKSPACE_TOPIC,
            methods::ARCHIVE_WORKSPACE_TOPIC,
            methods::FOCUS_WORKSPACE_TOPIC,
            methods::STEER_BOT_WORK,
        ] {
            let spec = methods::spec(method).unwrap();
            assert!(spec.forwardable && !spec.stream && spec.chat_content && !spec.local);
        }
    }

    #[tokio::test]
    async fn computer_use_rpc_specs_are_local_and_helpers_round_trip() {
        for method in [
            methods::GET_COMPUTER_USE_SETTINGS,
            methods::SET_COMPUTER_USE_SETTINGS,
            methods::GET_COMPUTER_USE_STATUS,
            methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
            methods::STOP_DESKTOP_CONTROL,
            methods::PRESENT_DESKTOP_PAUSE_WINDOW,
        ] {
            let spec = methods::spec(method).unwrap();
            assert!(spec.local && !spec.forwardable && !spec.stream && !spec.chat_content);
        }
        let desktop_tool = methods::spec(methods::DESKTOP_TOOL).unwrap();
        assert!(
            desktop_tool.local
                && !desktop_tool.forwardable
                && !desktop_tool.stream
                && desktop_tool.chat_content
        );

        struct ComputerUseStub {
            open_calls:
                std::sync::Mutex<Vec<(cypher_proto::ComputerUseSystemSettingsPane, Option<bool>)>>,
        }

        #[async_trait]
        impl RpcService for ComputerUseStub {
            async fn handle(
                &self,
                method: &str,
                params: serde_json::Value,
            ) -> Result<RpcReply, RpcError> {
                match method {
                    methods::GET_COMPUTER_USE_SETTINGS => {
                        RpcReply::value(&cypher_proto::ComputerUseSettings::default())
                    }
                    methods::SET_COMPUTER_USE_SETTINGS => {
                        let s: cypher_proto::ComputerUseSettings = parse_params(params)?;
                        RpcReply::value(&s.normalized())
                    }
                    methods::GET_COMPUTER_USE_STATUS => {
                        RpcReply::value(&cypher_proto::ComputerUseStatus {
                            platform_supported: true,
                            desktop_host_active: true,
                            enabled: true,
                            eligible: true,
                            screen_recording: cypher_proto::ComputerUsePermissionState::Granted,
                            accessibility: cypher_proto::ComputerUsePermissionState::Granted,
                            ready: true,
                            reason: None,
                            active_lock: None,
                            default_model: None,
                            background_only: None,
                            show_cursor: None,
                        })
                    }
                    methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS => {
                        let pane: cypher_proto::ComputerUseSystemSettingsPane =
                            serde_json::from_value(params.get("pane").cloned().unwrap_or_default())
                                .map_err(|e| RpcError::BadParams(e.to_string()))?;
                        let prompt_only = params
                            .get("promptOnly")
                            .map(|v| v.as_bool().expect("promptOnly must be boolean"));
                        self.open_calls.lock().unwrap().push((pane, prompt_only));
                        if prompt_only == Some(true) {
                            match pane {
                                cypher_proto::ComputerUseSystemSettingsPane::ScreenRecording => {
                                    RpcReply::value(&serde_json::json!({
                                        "ok": true,
                                        "outcome": "needs_system_settings",
                                    }))
                                }
                                cypher_proto::ComputerUseSystemSettingsPane::Accessibility => {
                                    // Simulate an older engine omitting `outcome` -> safe fallback.
                                    RpcReply::ok()
                                }
                            }
                        } else {
                            RpcReply::ok()
                        }
                    }
                    methods::STOP_DESKTOP_CONTROL => {
                        RpcReply::value(&cypher_proto::StopDesktopControlReply {
                            stopped: true,
                            released_chat_id: params
                                .get("chatId")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned),
                        })
                    }
                    methods::PRESENT_DESKTOP_PAUSE_WINDOW => {
                        let chat_id = params.get("chatId").and_then(serde_json::Value::as_str);
                        let request_id =
                            params.get("requestId").and_then(serde_json::Value::as_str);
                        assert!(chat_id.is_some() && request_id.is_some());
                        RpcReply::value(&cypher_proto::PresentDesktopPauseWindowReply {
                            presented: true,
                        })
                    }
                    other => Err(RpcError::UnknownMethod(other.into())),
                }
            }
        }

        let stub = Arc::new(ComputerUseStub {
            open_calls: std::sync::Mutex::new(Vec::new()),
        });
        let client = memory_client(stub.clone());
        let settings = client.get_computer_use_settings().await.unwrap();
        assert!(!settings.enabled);
        let updated = client
            .set_computer_use_settings(&cypher_proto::ComputerUseSettings {
                enabled: true,
                blocked_bundle_ids: vec!["com.example.Secret".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(updated.enabled);
        assert!(
            updated
                .blocked_bundle_ids
                .iter()
                .any(|id| id == "com.1password.1password")
        );
        let status = client.get_computer_use_status().await.unwrap();
        assert!(status.ready);
        let sr_outcome = client
            .request_computer_use_permission(
                cypher_proto::ComputerUseSystemSettingsPane::ScreenRecording,
            )
            .await
            .unwrap();
        assert_eq!(
            sr_outcome,
            ComputerUsePermissionPromptOutcome::NeedsSystemSettings
        );
        let legacy_outcome = client
            .request_computer_use_permission(
                cypher_proto::ComputerUseSystemSettingsPane::Accessibility,
            )
            .await
            .unwrap();
        assert_eq!(
            legacy_outcome,
            ComputerUsePermissionPromptOutcome::NeedsSystemSettings
        );
        client
            .open_computer_use_system_settings(
                cypher_proto::ComputerUseSystemSettingsPane::Accessibility,
            )
            .await
            .unwrap();
        assert_eq!(
            *stub.open_calls.lock().unwrap(),
            vec![
                (
                    cypher_proto::ComputerUseSystemSettingsPane::ScreenRecording,
                    Some(true),
                ),
                (
                    cypher_proto::ComputerUseSystemSettingsPane::Accessibility,
                    Some(true),
                ),
                (
                    cypher_proto::ComputerUseSystemSettingsPane::Accessibility,
                    None,
                ),
            ]
        );
        let stopped = client.stop_desktop_control(Some("chat-1")).await.unwrap();
        assert!(stopped.stopped);
        assert_eq!(stopped.released_chat_id.as_deref(), Some("chat-1"));
        let presented = client
            .present_desktop_pause_window("chat-1", "computer-use-resume-1")
            .await
            .unwrap();
        assert!(presented.presented);
    }
}
