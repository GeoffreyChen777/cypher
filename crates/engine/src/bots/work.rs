//! Coordination (docs/design/agent-bots.md §6, P2): *Work directly*,
//! plans, orchestration threads, worker sessions, Stop, limits, approvals
//! and the activity log.
//!
//! Which tools a thread gets is decided at spawn ([`work_tools`]); whether a
//! call may run is decided per call, against the bot row as it is now. Pi's
//! own tools run inside Pi, so the bot tools extension asks the engine
//! before each of them ([`Bots::direct_tool`]): that is where *Work
//! directly* switched off mid-run, permission control being off, and the
//! taint rule apply to them.
//!
//! The coordination tools are in [`coordinate`], the host loop that acts on
//! plan decisions and Stop in [`host`], the prompt sections and the
//! orchestration brief in [`text`], and a long plan's full text in the
//! workspace chat doc in [`bodies`].

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cypher_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use cypher_proto::{
    self as p, ActivityKind, ApprovalState, Bot, BotActivity, BotApproval, BotChat, BotOrigin,
    BotSegment, BotThread, BotWork, Chat, SandboxLevel, WorkState,
};

use super::Bots;
use crate::EngineError;
use crate::host::workspace_host::{Fields, WorkspaceHost};
use crate::pi::runtime::PiRuntimePaths;
use crate::util::{lock, new_id, off_runtime};

mod bodies;
mod coordinate;
mod host;
mod text;

/// The engine-only "tool" the bot tools extension calls before each of Pi's
/// own tools runs: the answer is `allow` or why not.
pub(super) const DIRECT_GATE: &str = "direct_tool";
const ALLOW: &str = "allow";

/// The coordination tools of the bot chat (the rest need an orchestration
/// thread).
const MAIN_TOOLS: [&str; 4] = ["propose_plan", "list_work", "get_work", "stop_work"];

/// How long an action waits for the owner's approval (§4.3).
const APPROVAL_WAIT: Duration = Duration::from_secs(10 * 60);
const APPROVAL_POLL: Duration = Duration::from_millis(400);
/// How long Landstrip's verdict on this device is trusted.
const SANDBOX_CHECK_TTL: Duration = Duration::from_secs(10 * 60);

/// What a thread is to this track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Role {
    /// The bot chat.
    Main,
    /// The orchestration thread of this work item.
    Work(String),
    /// Routine, peer and unknown threads: nothing from this track.
    Other,
}

pub(super) fn role(marker: &BotChat) -> Role {
    if marker.origin != BotOrigin::Owner {
        return Role::Other;
    }
    match &marker.thread {
        BotThread::Main => Role::Main,
        BotThread::Work { work_id } => Role::Work(work_id.clone()),
        _ => Role::Other,
    }
}

/// Active direct-work write lease on a local git checkout, held by one open
/// topic until its turn settles or the topic is archived.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteLease {
    bot_id: String,
    topic_chat_id: String,
    acquired_at: i64,
}

/// Which local checkout a direct tool call targets.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectTarget {
    None,
    /// Already targeting this topic's own isolated worktree.
    OwnWorktree(PathBuf),
    /// Targeting a granted local project checkout (may be contended by a sibling topic).
    SharedRepo {
        space_id: Option<String>,
        repo_root: PathBuf,
    },
}

/// This track's state shared by the tools and the host loop.
pub(super) struct WorkShared {
    /// The Pi runtime, for permission control's settings and status.
    pi_paths: Mutex<Option<PiRuntimePaths>>,
    /// Landstrip's verdict on this device (`doctor` spawns a process).
    sandbox: Mutex<Option<(Instant, Result<(), String>)>>,
    /// Held across every read-modify-write of a work row, so a tool and the
    /// host loop never overwrite each other's change.
    rows: Mutex<()>,
    approval_wait: Mutex<Duration>,
    /// The question each work thread last read from each session it follows
    /// (thread chat id, session id) → request id. `wait_for_session` hands a
    /// thread a question once; asked again about the same one, it waits for
    /// the owner's answer. Lost at a restart, when the question is read out
    /// once more.
    asked: Mutex<std::collections::HashMap<(String, String), String>>,
    /// Sessions known to carry their workspace's mark (`Chat::started_by`).
    marked: Mutex<std::collections::HashSet<String>>,
    /// Active direct-work write leases keyed by canonical local checkout path.
    write_leases: Mutex<std::collections::HashMap<PathBuf, WriteLease>>,
    /// Serializes isolated worktree provisioning on sibling checkout conflicts.
    lease_provision: tokio::sync::Mutex<()>,
    /// Test seam: awaited by `wait_for_session` after its first read of a
    /// pass, so a test can settle the session between its reads.
    pub(super) wait_read_hook: Mutex<Option<WaitReadHook>>,
    /// Passes of the host loop begun and finished so far: the barrier a test
    /// waits on before it asserts that a pass left something alone.
    pub(super) passes: [std::sync::atomic::AtomicU64; 2],
}

/// See [`WorkShared::wait_read_hook`].
#[doc(hidden)]
pub type WaitReadHook =
    std::sync::Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

impl Default for WorkShared {
    fn default() -> Self {
        Self {
            pi_paths: Default::default(),
            sandbox: Default::default(),
            rows: Default::default(),
            approval_wait: Mutex::new(APPROVAL_WAIT),
            asked: Default::default(),
            marked: Default::default(),
            write_leases: Default::default(),
            lease_provision: Default::default(),
            wait_read_hook: Default::default(),
            passes: Default::default(),
        }
    }
}

/// The tools of this track a thread may call, beyond the read tools: Pi's
/// own with *Work directly*; with *Coordinate*, plans and following up in
/// the bot chat and everything else in an orchestration thread. Routine and
/// peer threads get none.
pub(super) fn work_tools(marker: &BotChat, bot: Option<&Bot>) -> Vec<&'static str> {
    let Some(bot) = bot else {
        return Vec::new();
    };
    let caps = bot.capabilities;
    let mut tools = Vec::new();
    let role = role(marker);
    if role == Role::Other {
        return tools;
    }
    if caps.work_directly {
        tools.extend(p::BOT_DIRECT_TOOLS);
    }
    if caps.coordinate {
        match role {
            Role::Main => tools.extend(MAIN_TOOLS),
            // Proposing and stopping work are the workspace chat's; a
            // work thread ends its own work with finish_work.
            Role::Work(_) => {
                tools.extend(p::BOT_WORK_TOOLS.into_iter().filter(|tool| {
                    !matches!(*tool, "propose_plan" | "delegate_work" | "stop_work")
                }))
            }
            Role::Other => {}
        }
    }
    tools
}

/// This track's section of the thread's system prompt.
pub(super) fn work_prompt(
    workspace: &WorkspaceHost,
    bot: &Bot,
    marker: &BotChat,
) -> Option<String> {
    let role = role(marker);
    if role == Role::Other {
        let roots = workspace_roots(workspace, bot, marker);
        if roots.is_empty() {
            return None;
        }
        // A routine granted Work directly (§8).
        return Some(format!(
            "This routine may run commands and edit files with bash, read, write, edit, grep, \
             find and ls, under your owner's permission rules, in these local checkouts:\n{}\n\
             Stay inside these folders and the sandbox when possible. Commands that need \
             approval pause the run until your owner answers in Needs you; never bypass \
             approval. Change files only when the routine asks you to.",
            roots
                .iter()
                .map(|root| format!("- {root}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let roots = workspace_roots(workspace, bot, marker);
    text::prompt(bot, &role, &roots)
}

/// Returns `Some(canonical_worktree)` when `worktree` is an existing linked git
/// worktree belonging to `repo_root`.
pub(crate) fn linked_worktree_for_repo(worktree: &Path, repo_root: &Path) -> Option<PathBuf> {
    let canon_wt = std::fs::canonicalize(worktree)
        .ok()
        .filter(|p| p.is_dir())?;
    let canon_repo = std::fs::canonicalize(repo_root)
        .ok()
        .filter(|p| p.is_dir())?;
    if canon_wt == canon_repo {
        return None;
    }
    let dot_git = canon_wt.join(".git");
    if !std::fs::metadata(&dot_git).ok()?.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    let gitdir_path = Path::new(gitdir_raw);
    let resolved = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        canon_wt.join(gitdir_path)
    };
    let canon_gitdir = std::fs::canonicalize(resolved).ok()?;
    let repo_worktrees = std::fs::canonicalize(canon_repo.join(".git"))
        .ok()?
        .join("worktrees");
    canon_gitdir
        .starts_with(&repo_worktrees)
        .then_some(canon_wt)
}

/// The workspace roots an owner thread with *Work directly* gets: the
/// bot's scoped checkouts on this device (§4.4), canonical, as permission
/// control compares them. Projects on other devices are reached through
/// sessions.
pub(super) fn workspace_roots(
    workspace: &WorkspaceHost,
    bot: &Bot,
    marker: &BotChat,
) -> Vec<String> {
    workspace_roots_for_chat(workspace, bot, marker, None)
}

/// Like [`workspace_roots`], routing any granted local repository to the open
/// topic's assigned isolated worktree (`BotSegment.worktree_path`) when one was
/// provisioned for `chat_id`.
pub(super) fn workspace_roots_for_chat(
    workspace: &WorkspaceHost,
    bot: &Bot,
    marker: &BotChat,
    chat_id: Option<&str>,
) -> Vec<String> {
    if !works_directly(workspace, bot, marker) {
        return Vec::new();
    }
    let topic_wt = chat_id
        .filter(|_| role(marker) == Role::Main)
        .and_then(|id| workspace.record::<BotSegment>(p::KIND_BOT_SEGMENTS, id))
        .filter(|seg| seg.bot_id == bot.id && !seg.is_range() && seg.state == p::SegmentState::Open)
        .and_then(|seg| seg.worktree_path);
    let mut roots: Vec<String> = Vec::new();
    let spaces = workspace.read_spaces().unwrap_or_default();
    for space in super::granted_local_spaces(bot, spaces, workspace.device_id()) {
        let space_path = PathBuf::from(&space.path);
        let effective = topic_wt
            .as_deref()
            .and_then(|wt| linked_worktree_for_repo(Path::new(wt), &space_path))
            .unwrap_or_else(|| std::fs::canonicalize(&space_path).unwrap_or(space_path));
        let path = effective.to_string_lossy().into_owned();
        if !roots.contains(&path) {
            roots.push(path);
        }
    }
    roots
}

/// Whether a thread gets Pi's own tools: an owner thread while the bot has
/// *Work directly*, and a routine's thread when its routine was granted it
/// too (never more than an owner thread, §4.1).
pub(super) fn works_directly(workspace: &WorkspaceHost, bot: &Bot, marker: &BotChat) -> bool {
    if !bot.capabilities.work_directly {
        return false;
    }
    match role(marker) {
        Role::Main | Role::Work(_) => true,
        Role::Other => routine_works_directly(workspace, marker),
    }
}

/// A routine thread whose routine may work directly.
fn routine_works_directly(workspace: &WorkspaceHost, marker: &BotChat) -> bool {
    let (BotOrigin::Routine, BotThread::Routine { routine_id }) = (marker.origin, &marker.thread)
    else {
        return false;
    };
    workspace
        .record::<p::BotRoutine>(p::KIND_BOT_ROUTINES, routine_id)
        .is_some_and(|routine| routine.bot_id == marker.bot_id && routine.work_directly)
}

/// The permission level a bot thread's run spawns with, whatever its chat
/// row says (any owner device may write that): for an owner thread working
/// directly in local checkouts workspace-write, or for a plan's
/// coordinating session the level the owner gave the plan
/// ([`BotWork::effective_level`]); read-only for every other bot thread.
/// `None` for other chats.
pub(super) fn run_sandbox(workspace: &WorkspaceHost, chat: &Chat) -> Option<SandboxLevel> {
    let marker = chat.bot.as_ref().filter(|m| m.is_bot_thread())?;
    let writes = workspace
        .bot(&marker.bot_id)
        .ok()
        .flatten()
        .is_some_and(|bot| {
            !workspace_roots_for_chat(workspace, &bot, marker, Some(&chat.id)).is_empty()
        });
    if !writes {
        return Some(SandboxLevel::ReadOnly);
    }
    Some(match role(marker) {
        Role::Work(work_id) => workspace
            .record::<BotWork>(p::KIND_BOT_WORK, &work_id)
            .filter(|work| work.bot_id == marker.bot_id)
            .map_or(SandboxLevel::WorkspaceWrite, |work| work.effective_level()),
        _ => SandboxLevel::WorkspaceWrite,
    })
}

/// The `direct_tool` gate's arguments: the Pi tool and what it touches.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct DirectCall {
    tool: String,
    command: Option<String>,
    path: Option<String>,
}

impl DirectCall {
    /// The call in plain words, for an approval.
    fn describe(&self) -> String {
        match (&self.command, &self.path) {
            (Some(command), _) => format!("Run `{}`", p::clip(command, 300)),
            (None, Some(path)) => match self.tool.as_str() {
                "write" => format!("Write {path}"),
                "edit" => format!("Edit {path}"),
                _ => format!("Use {} on {path}", self.tool),
            },
            (None, None) => format!("Use the {} tool", self.tool),
        }
    }

    /// Only these act; reading under permission control needs no approval.
    fn acts(&self) -> bool {
        matches!(
            self.tool.as_str(),
            "bash" | "write" | "edit" | "request_permission"
        )
    }

    /// Whether this call may modify files or git state in a local checkout.
    /// Read-only calls never conflict across sibling topics.
    fn is_mutating(&self) -> bool {
        match self.tool.as_str() {
            "write" | "edit" => true,
            "read" | "grep" | "find" | "ls" | "request_permission" => false,
            "bash" => match self.command.as_deref() {
                Some(cmd) => !is_read_only_bash(cmd),
                None => true,
            },
            _ => self.acts(),
        }
    }
}

/// Conservative check for single read-only shell commands that cannot mutate a
/// local git checkout. Anything with redirection, chaining, subshells, or an
/// unknown command is treated as mutating.
fn is_read_only_bash(command: &str) -> bool {
    let cmd = command.trim();
    if cmd.is_empty() {
        return true;
    }
    if cmd.contains('\n')
        || cmd.contains('\r')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains(';')
        || cmd.contains('|')
        || cmd.contains('&')
        || cmd.contains('`')
        || cmd.contains("$(")
    {
        return false;
    }
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let Some(&first) = tokens.first() else {
        return true;
    };
    match first {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "stat" | "tree" | "rg" | "grep"
        | "which" | "file" | "diff" => true,
        "find" => !tokens.iter().any(|t| {
            matches!(
                *t,
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fprintf"
            )
        }),
        "git" => {
            let mut i = 1;
            while i < tokens.len() {
                match tokens[i] {
                    "-C" | "--git-dir" | "--work-tree" | "-c" => i += 2,
                    "--no-pager" | "--paginate" | "--bare" => i += 1,
                    s if s.starts_with("--git-dir=") || s.starts_with("--work-tree=") => i += 1,
                    _ => break,
                }
            }
            let Some(&sub) = tokens.get(i) else {
                return true;
            };
            match sub {
                "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree"
                | "blame" | "describe" | "shortlog" | "rev-list" | "show-ref" => true,
                "branch" => tokens[i + 1..].iter().all(|arg| {
                    matches!(
                        *arg,
                        "-a" | "--all"
                            | "-r"
                            | "--remotes"
                            | "-l"
                            | "--list"
                            | "-v"
                            | "-vv"
                            | "--show-current"
                            | "--contains"
                            | "--merged"
                            | "--no-merged"
                    )
                }),
                "worktree" => matches!(tokens.get(i + 1).copied(), Some("list")),
                _ => false,
            }
        }
        _ => false,
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return cypher_env::home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return cypher_env::home_dir().join(rest);
    }
    PathBuf::from(raw)
}

/// Canonicalize `path`, or canonicalize its nearest existing ancestor and
/// re-append the remaining components (so `write` to a not-yet-created file
/// still resolves symlinks like `/var` → `/private/var`).
fn canonicalize_or_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return Some(canon);
        }
        cur = parent;
    }
    None
}

impl Bots {
    /// Start this track's host loop (called once at engine start).
    pub(super) fn start_work_host(&self) {
        let task = tokio::spawn(host::run(self.clone(), self.hosts_cancelled()));
        self.keep_host_task(task);
    }

    /// Hand the work track the Pi runtime, whose permission control guards
    /// a bot's shell and file tools.
    pub fn set_pi_runtime(&self, paths: PiRuntimePaths) {
        *lock(&self.inner.work.pi_paths) = Some(paths);
        *lock(&self.inner.work.sandbox) = None;
    }

    /// Test seam: `hook` runs inside every `wait_for_session` pass after
    /// its first read (the session's status row) and before the rest.
    #[doc(hidden)]
    pub fn set_wait_read_hook(&self, hook: WaitReadHook) {
        *lock(&self.inner.work.wait_read_hook) = Some(hook);
    }

    /// Test seam: `(begun, finished)` passes of the work host. A test that
    /// asserts a pass did *not* act reads `begun` after its change and waits
    /// until `finished` passes it: that pass began after the change.
    #[doc(hidden)]
    pub fn work_passes(&self) -> (u64, u64) {
        let [begun, finished] = &self.inner.work.passes;
        (
            begun.load(std::sync::atomic::Ordering::SeqCst),
            finished.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// Tests: how long an action waits for the owner's approval.
    #[doc(hidden)]
    pub fn set_approval_wait(&self, wait: Duration) {
        *lock(&self.inner.work.approval_wait) = wait;
    }

    /// Tests: taint a thread the way `ask_bot` does (§4.3).
    #[doc(hidden)]
    pub fn taint_thread(&self, chat_id: &str, reason: &str) {
        self.inner.taint.mark(chat_id, reason);
    }

    /// Release every direct-work checkout write lease currently held by
    /// `chat_id` (called when a turn finishes or a topic is archived/closed).
    pub fn release_write_leases(&self, chat_id: &str) {
        lock(&self.inner.work.write_leases).retain(|_, lease| lease.topic_chat_id != chat_id);
    }

    /// Drop write leases whose holding topic is no longer open or whose session
    /// settled at or after the lease was acquired.
    pub(super) fn clear_settled_write_leases(
        &self,
        settled_at: impl Fn(&str) -> Option<i64>,
        is_open: impl Fn(&str, &str) -> bool,
    ) {
        lock(&self.inner.work.write_leases).retain(|_, lease| {
            if !is_open(&lease.bot_id, &lease.topic_chat_id) {
                return false;
            }
            !settled_at(&lease.topic_chat_id).is_some_and(|at| at >= lease.acquired_at)
        });
    }

    fn is_topic_still_open(&self, bot_id: &str, chat_id: &str) -> bool {
        self.inner
            .workspace
            .bot(bot_id)
            .ok()
            .flatten()
            .is_some_and(|bot| {
                super::topics::is_open_workspace_topic_chat(&self.inner.workspace, &bot, chat_id)
            })
    }

    /// Answer `tool` when it is one of this track's; `None` otherwise.
    pub(super) async fn work_tool(
        &self,
        chat: &Chat,
        marker: &BotChat,
        tool: &str,
        args: &serde_json::Value,
    ) -> Option<Result<String, EngineError>> {
        if tool == DIRECT_GATE {
            return Some(Ok(self.direct_tool(chat, marker, args).await));
        }
        if !p::BOT_WORK_TOOLS.contains(&tool) {
            return None;
        }
        Some(self.coordination_tool(chat, marker, tool, args).await)
    }

    /// Whether one of Pi's own tools may run now: `allow`, or why not in
    /// words the model reads as the tool's result.
    async fn direct_tool(&self, chat: &Chat, marker: &BotChat, args: &serde_json::Value) -> String {
        let call: DirectCall = serde_json::from_value(args.clone()).unwrap_or_default();
        let tool = if call.tool.is_empty() {
            "this tool"
        } else {
            call.tool.as_str()
        };
        let bot = match self.inner.workspace.bot(&marker.bot_id) {
            Ok(Some(bot)) => bot,
            _ => return "This workspace has been deleted, so it can't use any tools.".into(),
        };
        if role(marker) == Role::Other && !routine_works_directly(&self.inner.workspace, marker) {
            return format!("{tool} isn't available in this session.");
        }
        if role(marker) == Role::Main
            && !super::topics::is_open_workspace_topic_chat(&self.inner.workspace, &bot, &chat.id)
        {
            return format!("{tool} isn't available in an archived topic.");
        }
        if !bot.capabilities.work_directly {
            return format!(
                "Your owner turned off Work directly, so you can't use {tool} any more. Say \
                 what you would have done instead."
            );
        }
        if let Err(why) = self.permission_control().await {
            return why;
        }
        if call.acts()
            && let Some(reason) = self.inner.taint.reason(&chat.id)
        {
            let work_id = match role(marker) {
                Role::Work(id) => Some(id),
                _ => None,
            };
            if let Err(err) = self
                .ask_owner(&bot, chat, work_id.as_deref(), call.describe(), reason)
                .await
            {
                return err.to_string();
            }
        }
        if role(marker) == Role::Main
            && call.is_mutating()
            && let Some(redirect) = self.guard_checkout_write(&bot, chat, &call).await
        {
            return redirect;
        }
        ALLOW.into()
    }

    /// Resolve which local granted checkout (or this topic's own isolated
    /// worktree) a direct tool call targets.
    fn resolve_direct_target(&self, bot: &Bot, chat: &Chat, call: &DirectCall) -> DirectTarget {
        let ws = &self.inner.workspace;
        let segment_wt = ws
            .record::<BotSegment>(p::KIND_BOT_SEGMENTS, &chat.id)
            .filter(|seg| {
                seg.bot_id == bot.id && !seg.is_range() && seg.state == p::SegmentState::Open
            })
            .and_then(|seg| seg.worktree_path)
            .and_then(|wt| std::fs::canonicalize(wt).ok())
            .filter(|p| p.is_dir());

        let spaces: Vec<(String, PathBuf, String)> = super::granted_local_spaces(
            bot,
            ws.read_spaces().unwrap_or_default(),
            self.device_id(),
        )
        .into_iter()
        .filter_map(|space| {
            let canon = std::fs::canonicalize(&space.path).ok()?;
            canon.is_dir().then_some((space.id, canon, space.path))
        })
        .collect();

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(raw_path) = call
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let expanded = expand_tilde(raw_path);
            if let Some(canon) = canonicalize_or_ancestor(&expanded) {
                candidates.push(canon);
            }
        }
        if let Some(cmd) = call.command.as_deref() {
            if let Some(ref wt) = segment_wt {
                let wt_str = wt.to_string_lossy();
                if cmd.contains(wt_str.as_ref()) {
                    return DirectTarget::OwnWorktree(wt.clone());
                }
            }
            for token in cmd.split(|c: char| {
                c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '"' | '\'' | '=')
            }) {
                let token = token.trim();
                if token.starts_with('/') || token.starts_with("~/") || token == "~" {
                    let expanded = expand_tilde(token);
                    if let Some(canon) = canonicalize_or_ancestor(&expanded) {
                        candidates.push(canon);
                    }
                }
            }
            for (space_id, canon, raw) in &spaces {
                let canon_str = canon.to_string_lossy();
                if cmd.contains(canon_str.as_ref()) || cmd.contains(raw.as_str()) {
                    candidates.push(canon.clone());
                    let _ = space_id;
                }
            }
        }
        if candidates.is_empty()
            && let Some(cwd) = chat.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && let Some(canon) = canonicalize_or_ancestor(&expand_tilde(cwd))
        {
            candidates.push(canon);
        }

        if let Some(ref wt) = segment_wt
            && candidates.iter().any(|c| c.starts_with(wt))
        {
            return DirectTarget::OwnWorktree(wt.clone());
        }

        let mut best: Option<(usize, String, PathBuf)> = None;
        for cand in &candidates {
            for (space_id, canon, _) in &spaces {
                if cand.starts_with(canon) {
                    let depth = canon.components().count();
                    if best.as_ref().is_none_or(|(d, _, _)| depth > *d) {
                        best = Some((depth, space_id.clone(), canon.clone()));
                    }
                }
            }
        }
        match best {
            Some((_, space_id, repo_root)) => DirectTarget::SharedRepo {
                space_id: Some(space_id),
                repo_root,
            },
            None => DirectTarget::None,
        }
    }

    /// Guard a mutating direct-work tool call against checkout conflicts with
    /// sibling open topics. Returns `None` when the call may proceed (`allow`),
    /// or `Some(message)` after provisioning an isolated linked worktree for
    /// this topic and redirecting the call there.
    async fn guard_checkout_write(
        &self,
        bot: &Bot,
        chat: &Chat,
        call: &DirectCall,
    ) -> Option<String> {
        let (space_id, repo_root) = match self.resolve_direct_target(bot, chat, call) {
            DirectTarget::None => return None,
            DirectTarget::OwnWorktree(wt) => {
                lock(&self.inner.work.write_leases).insert(
                    wt,
                    WriteLease {
                        bot_id: bot.id.clone(),
                        topic_chat_id: chat.id.clone(),
                        acquired_at: p::now_ms(),
                    },
                );
                return None;
            }
            DirectTarget::SharedRepo {
                space_id,
                repo_root,
            } => (space_id, repo_root),
        };

        let acquire_or_holder = || -> Option<WriteLease> {
            let now = p::now_ms();
            let mut leases = lock(&self.inner.work.write_leases);
            let stale = leases.get(&repo_root).is_some_and(|lease| {
                lease.topic_chat_id != chat.id
                    && !self.is_topic_still_open(&lease.bot_id, &lease.topic_chat_id)
            });
            if stale {
                leases.remove(&repo_root);
            }
            match leases.get(&repo_root) {
                Some(holder) if holder.topic_chat_id != chat.id => Some(holder.clone()),
                _ => {
                    leases.insert(
                        repo_root.clone(),
                        WriteLease {
                            bot_id: bot.id.clone(),
                            topic_chat_id: chat.id.clone(),
                            acquired_at: now,
                        },
                    );
                    None
                }
            }
        };

        acquire_or_holder()?;

        // Serialize conflict provisioning so parallel calls in the second topic
        // create at most one linked worktree.
        let _prov = self.inner.work.lease_provision.lock().await;
        let holder = acquire_or_holder()?;

        let holder_label = self
            .inner
            .workspace
            .record::<BotSegment>(p::KIND_BOT_SEGMENTS, &holder.topic_chat_id)
            .map(|seg| p::card_title(&seg))
            .unwrap_or_else(|| holder.topic_chat_id.clone());

        // Reuse an already-assigned valid linked worktree for this topic & repo.
        let existing_seg = self
            .inner
            .workspace
            .record::<BotSegment>(p::KIND_BOT_SEGMENTS, &chat.id);
        let existing_wt = existing_seg
            .as_ref()
            .and_then(|seg| seg.worktree_path.as_deref())
            .and_then(|wt| linked_worktree_for_repo(Path::new(wt), &repo_root));

        let wt_path = if let Some(wt) = existing_wt {
            wt
        } else {
            if !self.inner.repos.is_repo(&repo_root).await {
                return Some(format!(
                    "Another open topic (\"{holder_label}\") is currently writing to {}. \
                     Wait for its turn to finish before modifying files in this folder.",
                    repo_root.display()
                ));
            }
            let base = self
                .inner
                .repos
                .current_branch(&repo_root)
                .await
                .ok()
                .filter(|b| !b.is_empty() && b != "HEAD")
                .unwrap_or_else(|| "HEAD".into());
            let wt = match self.inner.repos.create_worktree(&repo_root, &base).await {
                Ok(wt) => wt,
                Err(err) => {
                    tracing::warn!(
                        bot = %bot.id,
                        chat = %chat.id,
                        repo = %repo_root.display(),
                        error = %err,
                        "isolated worktree provisioning failed on topic write conflict"
                    );
                    return Some(format!(
                        "Another open topic (\"{holder_label}\") is currently writing to {}, \
                         and creating an isolated git worktree failed: {err}.",
                        repo_root.display()
                    ));
                }
            };
            let wt_path =
                std::fs::canonicalize(&wt.path).unwrap_or_else(|_| PathBuf::from(&wt.path));
            let wt_str = wt_path.to_string_lossy().into_owned();

            // Persist `worktreePath` on this topic's `BotSegment`.
            let write_seg = match existing_seg {
                Some(mut seg) => {
                    seg.worktree_path = Some(wt_str.clone());
                    self.inner.workspace.put_record(
                        p::KIND_BOT_SEGMENTS,
                        &seg.id,
                        &seg,
                        Fields::Only(&["worktreePath"]),
                    )
                }
                None => {
                    let mut seg = Bots::first_row(bot);
                    seg.id = chat.id.clone();
                    seg.chat_id = chat.id.clone();
                    seg.worktree_path = Some(wt_str.clone());
                    self.inner.workspace.put_record(
                        p::KIND_BOT_SEGMENTS,
                        &seg.id,
                        &seg,
                        Fields::All,
                    )
                }
            };
            if let Err(err) = write_seg {
                tracing::warn!(
                    bot = %bot.id,
                    chat = %chat.id,
                    error = %err,
                    "could not record worktreePath on topic segment"
                );
            }

            self.log(
                &bot.id,
                ActivityKind::WorktreeCreated,
                format!(
                    "Assigned isolated worktree {} ({}) to avoid write conflict with \"{}\"",
                    wt_str, wt.branch, holder_label
                ),
                Some(&chat.id),
                None,
                space_id.as_deref(),
            );

            let notice_text = format!(
                "Another open topic (\"{holder_label}\") is currently writing to {}. \
                 To avoid checkout conflicts, Cypher created an isolated git worktree for this \
                 topic at {} (branch {}). Direct file edits and commands for this repository \
                 are routed to this worktree.",
                repo_root.display(),
                wt_str,
                wt.branch
            );
            self.emit_worktree_notice(&chat.id, &notice_text);
            wt_path
        };

        let wt_str = wt_path.to_string_lossy().into_owned();
        lock(&self.inner.work.write_leases).insert(
            wt_path,
            WriteLease {
                bot_id: bot.id.clone(),
                topic_chat_id: chat.id.clone(),
                acquired_at: p::now_ms(),
            },
        );
        Some(format!(
            "Another open topic (\"{holder_label}\") is currently writing to {}. \
             An isolated git worktree has been provisioned for this topic at {wt_str} — \
             retry this operation using {wt_str} instead.",
            repo_root.display()
        ))
    }

    /// Record a clear worktree-assignment notice in `chat_id`'s doc (once) and
    /// surface it on the session status strip if active.
    fn emit_worktree_notice(&self, chat_id: &str, text: &str) {
        let now = p::now_ms();
        let entry_id = format!("worktree-conflict-{chat_id}");
        match self.inner.doc_host.open(chat_id) {
            Ok(handle) => {
                let already = handle
                    .doc()
                    .read_entries()
                    .is_ok_and(|entries| entries.iter().any(|e| e.id == entry_id));
                if !already {
                    let entry = SessionMessageEntry {
                        id: entry_id,
                        role: MessageRole::Assistant,
                        parts: vec![MessagePart::Text {
                            id: "t0".into(),
                            text: text.to_string(),
                            agent_text: None,
                        }],
                        created_at: now,
                        device_id: self.device_id().to_string(),
                        status: Some(MessageStatus::Complete),
                        continuation_of: None,
                        completed_at: Some(now),
                        comments: Vec::new(),
                        models: Vec::new(),
                        turn_changes: None,
                        recovery: None,
                    };
                    if let Err(err) = handle.doc().push_message(&entry) {
                        tracing::warn!(chat = %chat_id, error = %err, "worktree notice write failed");
                    } else {
                        self.inner.doc_host.flush_chat_sync(chat_id);
                    }
                }
            }
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "worktree notice doc open failed");
            }
        }
        if let Some(sessions) = self.inner.doc_host.sessions() {
            sessions.set_notice(chat_id, p::NoticeLevel::Info, text);
        }
    }

    /// Permission control guards a bot's shell and file tools; while it is
    /// off, or cannot enforce on this device, those tools don't run.
    async fn permission_control(&self) -> Result<(), String> {
        let paths = lock(&self.inner.work.pi_paths).clone().ok_or_else(|| {
            "Pi isn't set up on this device, so shell and file tools are off for workspaces."
                .to_string()
        })?;
        let switch_paths = paths.clone();
        let enabled =
            off_runtime(move || crate::pi::permissions::control_enabled_on(&switch_paths))
                .await
                .unwrap_or(false);
        if !enabled {
            return Err(
                "Permission control is off on this device, so workspaces can't use shell and \
                 file tools. Your owner can turn it on in Settings → Permissions."
                    .into(),
            );
        }
        let cached = lock(&self.inner.work.sandbox)
            .as_ref()
            .filter(|(at, _)| at.elapsed() < SANDBOX_CHECK_TTL)
            .map(|(_, verdict)| verdict.clone());
        let verdict = match cached {
            Some(verdict) => verdict,
            None => {
                let verdict = off_runtime(move || {
                    let status = crate::pi::permissions::status(&paths);
                    if status.installed && status.sandbox_available {
                        Ok(())
                    } else {
                        Err(status
                            .error
                            .unwrap_or_else(|| "the OS sandbox does not work here".into()))
                    }
                })
                .await
                .unwrap_or_else(Err);
                *lock(&self.inner.work.sandbox) = Some((Instant::now(), verdict.clone()));
                verdict
            }
        };
        verdict.map_err(|error| {
            format!(
                "Permission control can't enforce anything on this device ({error}), so workspaces \
                 can't use shell and file tools."
            )
        })
    }

    /// Ask the owner to approve `action` and wait for the answer (§4.3):
    /// `Ok` once approved; declined, unanswered in time or stopped work is
    /// an error the model reads.
    pub(super) async fn ask_owner(
        &self,
        bot: &Bot,
        chat: &Chat,
        work_id: Option<&str>,
        action: String,
        reason: String,
    ) -> Result<(), EngineError> {
        let ws = &self.inner.workspace;
        let mut approval = BotApproval {
            id: new_id(),
            bot_id: bot.id.clone(),
            thread_chat_id: chat.id.clone(),
            work_id: work_id.map(String::from),
            action,
            reason,
            created_at: p::now_ms(),
            state: ApprovalState::Pending,
            decision: None,
        };
        approval.clamp();
        ws.put_record(
            p::KIND_BOT_APPROVALS,
            &approval.id,
            &approval,
            Fields::Except(BotApproval::OWNER_FIELDS),
        )?;
        self.log(
            &bot.id,
            ActivityKind::ApprovalAsked,
            format!("Asked for approval: {}", approval.action),
            Some(&chat.id),
            work_id,
            None,
        );
        let wait = *lock(&self.inner.work.approval_wait);
        let deadline = tokio::time::Instant::now() + wait;
        let cancelled = self.hosts_cancelled();
        let outcome = loop {
            let row: Option<BotApproval> = ws.record(p::KIND_BOT_APPROVALS, &approval.id);
            match row.as_ref().and_then(|row| row.decision.as_ref()) {
                Some(decision) if decision.approve => break ApprovalState::Approved,
                Some(_) => break ApprovalState::Declined,
                None if row.is_none() => break ApprovalState::Declined,
                None => {}
            }
            let stopped = work_id.is_some_and(|id| {
                ws.record::<BotWork>(p::KIND_BOT_WORK, id)
                    .is_none_or(|work| work.stop_requested_at.is_some() || !work.is_live())
            });
            if stopped || tokio::time::Instant::now() >= deadline {
                break ApprovalState::Expired;
            }
            tokio::select! {
                () = cancelled.cancelled() => break ApprovalState::Expired,
                () = tokio::time::sleep(APPROVAL_POLL) => {}
            }
        };
        approval.state = outcome;
        if let Err(err) = ws.put_record(
            p::KIND_BOT_APPROVALS,
            &approval.id,
            &approval,
            Fields::Only(&["state"]),
        ) {
            tracing::warn!(error = %err, "could not record an approval's outcome");
        }
        match outcome {
            ApprovalState::Approved => Ok(()),
            ApprovalState::Declined => Err(EngineError::Other(format!(
                "Your owner declined this, so it didn't happen: {}.",
                approval.action
            ))),
            _ => Err(EngineError::Other(format!(
                "Your owner didn't approve this in time, so it didn't happen: {}.",
                approval.action
            ))),
        }
    }

    /// Append one line to the bot's activity log (the audit trail).
    pub(super) fn log(
        &self,
        bot_id: &str,
        kind: ActivityKind,
        text: String,
        chat_id: Option<&str>,
        work_id: Option<&str>,
        space_id: Option<&str>,
    ) {
        let mut activity = BotActivity {
            id: new_id(),
            bot_id: bot_id.to_string(),
            at: p::now_ms(),
            kind,
            text,
            chat_id: chat_id.map(String::from),
            work_id: work_id.map(String::from),
            space_id: space_id.map(String::from),
        };
        activity.clamp();
        if let Err(err) = self.inner.workspace.put_record(
            p::KIND_BOT_ACTIVITY,
            &activity.id,
            &activity,
            Fields::All,
        ) {
            tracing::warn!(bot = %bot_id, error = %err, "could not log bot activity");
        }
    }

    /// Change one work row under the row lock and write the host's fields
    /// back; `None` when the row is gone. The owner's fields are never
    /// written here. No doc I/O happens under the lock: a body is written
    /// before, and its rev handed to `edit`.
    pub(super) fn edit_work<T>(
        &self,
        work_id: &str,
        edit: impl FnOnce(&mut BotWork) -> T,
    ) -> Result<Option<T>, EngineError> {
        let _guard = lock(&self.inner.work.rows);
        let ws = &self.inner.workspace;
        let Some(mut work) = ws.record::<BotWork>(p::KIND_BOT_WORK, work_id) else {
            return Ok(None);
        };
        let was_running = work.state == WorkState::Running;
        let out = edit(&mut work);
        // However it ended (finish_work, a settled run, Stop): its chat is
        // owed the result notice.
        if was_running
            && matches!(
                work.state,
                WorkState::Done | WorkState::Failed | WorkState::Stopped
            )
        {
            work.notify = true;
        }
        work.clamp();
        ws.put_record(
            p::KIND_BOT_WORK,
            work_id,
            &work,
            Fields::Except(BotWork::OWNER_FIELDS),
        )?;
        Ok(Some(out))
    }

    /// The bot's private folder (every thread's cwd).
    pub(crate) fn folder(&self, bot_id: &str) -> std::path::PathBuf {
        self.inner.root.join(bot_id)
    }
}

/// Whether `path` is `root` or inside it (by components, so `/a/bc` is not
/// inside `/a/b`).
pub(super) fn is_within(path: &str, root: &str) -> bool {
    Path::new(path).starts_with(Path::new(root))
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use cypher_proto::{BotCapabilities, BotScope};

    use super::*;

    fn bot(caps: BotCapabilities) -> Bot {
        Bot {
            id: "b".into(),
            name: "Bob".into(),
            icon: None,
            color: None,
            host_device_id: "dev".into(),
            chat_id: "bot-chat".into(),
            instructions: None,
            scope: BotScope::default(),
            capabilities: caps,
            paused: false,
            created_at: DateTime::from_timestamp_millis(0).unwrap(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        }
    }

    fn caps(work_directly: bool, coordinate: bool) -> BotCapabilities {
        BotCapabilities {
            work_directly,
            coordinate,
            steer: false,
        }
    }

    fn work_thread() -> BotChat {
        BotChat::thread(
            "b",
            BotOrigin::Owner,
            BotThread::Work {
                work_id: "w1".into(),
            },
        )
    }

    #[test]
    fn tools_follow_the_thread_and_the_capabilities() {
        let main = BotChat::owner("b");
        let thread = work_thread();
        assert!(work_tools(&main, Some(&bot(caps(false, false)))).is_empty());
        assert_eq!(
            work_tools(&main, Some(&bot(caps(true, false)))),
            p::BOT_DIRECT_TOOLS
        );
        assert_eq!(
            work_tools(&main, Some(&bot(caps(false, true)))),
            ["propose_plan", "list_work", "get_work", "stop_work"]
        );
        let worker_tools = work_tools(&thread, Some(&bot(caps(false, true))));
        assert!(
            !worker_tools.contains(&"propose_plan")
                && !worker_tools.contains(&"delegate_work")
                && !worker_tools.contains(&"stop_work")
        );
        assert_eq!(worker_tools.len(), p::BOT_WORK_TOOLS.len() - 3);
        let both = work_tools(&thread, Some(&bot(caps(true, true))));
        assert!(both.contains(&"bash") && both.contains(&"start_session"));
        for origin in [BotOrigin::Routine, BotOrigin::Peer] {
            for thread in [
                BotThread::Main,
                BotThread::Routine {
                    routine_id: "r".into(),
                },
                BotThread::Peer {
                    connection_id: "c".into(),
                },
            ] {
                let marker = BotChat::thread("b", origin, thread);
                assert!(work_tools(&marker, Some(&bot(caps(true, true)))).is_empty());
            }
        }
        // An owner thread of a kind this engine doesn't know gets nothing.
        let unknown = BotChat::thread("b", BotOrigin::Owner, BotThread::Unknown);
        assert!(work_tools(&unknown, Some(&bot(caps(true, true)))).is_empty());
        assert!(work_tools(&main, None).is_empty());
    }

    #[test]
    fn direct_calls_read_as_actions() {
        let call = |tool: &str, command: Option<&str>, path: Option<&str>| DirectCall {
            tool: tool.into(),
            command: command.map(Into::into),
            path: path.map(Into::into),
        };
        assert_eq!(
            call("bash", Some("cargo test"), None).describe(),
            "Run `cargo test`"
        );
        assert_eq!(
            call("write", None, Some("/w/a.rs")).describe(),
            "Write /w/a.rs"
        );
        assert!(call("bash", None, None).acts());
        assert!(call("edit", None, None).acts());
        assert!(!call("read", None, Some("/w/a.rs")).acts());
        assert!(!call("grep", None, None).acts());
        assert!(!call("read", None, Some("/w/a.rs")).is_mutating());
        assert!(!call("grep", None, None).is_mutating());
        assert!(!call("bash", Some("git -C /w/repo status"), None).is_mutating());
        assert!(!call("bash", Some("git log -n 5"), None).is_mutating());
        assert!(!call("bash", Some("ls -la /w/repo"), None).is_mutating());
        assert!(call("bash", Some("git -C /w/repo commit -m hi"), None).is_mutating());
        assert!(call("bash", Some("echo x > /w/repo/a.txt"), None).is_mutating());
        assert!(call("bash", Some("cargo test"), None).is_mutating());
        assert!(call("write", None, Some("/w/repo/a.rs")).is_mutating());
        assert!(call("edit", None, Some("/w/repo/a.rs")).is_mutating());
    }

    #[test]
    fn paths_are_within_roots_by_component() {
        assert!(is_within("/w/billing", "/w/billing"));
        assert!(is_within("/w/billing/src", "/w/billing"));
        assert!(!is_within("/w/billing-old", "/w/billing"));
    }
}
