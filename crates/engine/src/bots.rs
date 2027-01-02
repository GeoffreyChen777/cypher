//! Agent bots hosted on this engine (docs/design/agent-bots.md §6–7).
//!
//! A bot's threads run through the normal sessions engine; what makes one a
//! bot thread is its run profile ([`profile::bot_env`]: the tools its origin
//! allows plus the system prompt for that origin) and the `BotTool` RPC its
//! tools call ([`Bots::tool`]). Every tool
//! call re-reads the bot row and resolves its scope against the current
//! registry, so a scope edit applies to the next call, and anything outside
//! the scope answers exactly like something that does not exist.
//!
//! Each bot has a private, empty working folder under the profile store
//! (`<store>/bots/<bot id>`): Pi needs a cwd, and an empty one loads no
//! project context files. Beside it, `<store>/bots-index.sqlite` is the
//! search index over what this device's bots may read ([`index`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde::Deserialize;

use cypher_proto::{
    Bot, BotChat, BotOrigin, BotScope, Chat, ChatConfig, HarnessId, ReasoningLevel, SandboxLevel,
};

use crate::EngineError;
use crate::git::repos::Repos;
use crate::host::doc_host::DocHost;
use crate::host::workspace_host::WorkspaceHost;
use crate::util::{lock, new_id};

pub(crate) use network::scrub_secrets;
pub use network::{BotEdge, HttpBotEdge, InviteReply, NetError, Owner, OwnerProfile, SIGNED_OUT};
pub(crate) use prompt::space_name as prompt_space_name;

mod activity;
mod git;
mod history;
mod index;
mod memory;
mod migrate;
mod network;
mod notice;
pub mod profile;
mod prompt;
mod shortcuts;
mod taint;
#[cfg(test)]
mod tests;
mod tools;
pub mod topics;
mod work;

pub use work::BotToolOutput;
pub(crate) use work::linked_worktree_for_repo;

/// The argument the `BotTool` RPC sets to the calling Pi tool call's id
/// (the plan card is drawn at it); never taken from the model's arguments.
pub const TOOL_CALL_ID_ARG: &str = "_toolCallId";

/// `CreateBot` parameters (the target device is the bot's host).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateBot {
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub scope: BotScope,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningLevel>,
    /// Absent from older clients: a new bot's defaults.
    #[serde(default)]
    pub capabilities: Option<cypher_proto::BotCapabilities>,
    #[serde(default)]
    pub plans: cypher_proto::PlanSettings,
    #[serde(default)]
    pub session_choice: cypher_proto::SessionChoice,
}

/// A session's model, thinking level and Fast mode, as a tool names them.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ChoiceArgs {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thinking: Option<String>,
    #[serde(default)]
    pub fast: Option<bool>,
}

impl ChoiceArgs {
    /// The choice, or what's wrong with it in words the model reads.
    pub(crate) fn choice(&self) -> Result<cypher_proto::SessionChoice, String> {
        let thinking = match self.thinking.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(word) => Some(
                cypher_proto::ReasoningLevel::CHOOSABLE
                    .into_iter()
                    .find(|level| level.word().eq_ignore_ascii_case(word))
                    .ok_or_else(|| {
                        format!(
                            "\"{word}\" is no thinking level; use one of {}.",
                            cypher_proto::ReasoningLevel::CHOOSABLE
                                .map(cypher_proto::ReasoningLevel::word)
                                .join(", ")
                        )
                    })?,
            ),
        };
        let mut choice = cypher_proto::SessionChoice {
            model: self.model.clone(),
            thinking,
            fast: self.fast,
        };
        choice.clamp();
        Ok(choice)
    }
}

/// The projects `bot`'s scope grants on `device_id`, in `spaces` order: what
/// its owner threads may work in directly, the folders its own chat's Files
/// and Changes panels may open beside its private one, and the checkouts the
/// diff watch follows for it. Projects on other devices are reached through
/// sessions there.
pub(crate) fn granted_local_spaces(
    bot: &Bot,
    spaces: Vec<cypher_proto::Space>,
    device_id: &str,
) -> Vec<cypher_proto::Space> {
    spaces
        .into_iter()
        .filter(|space| space.device_id == device_id && bot.scope.sees_space(&space.id))
        .collect()
}

/// This engine's bot service: creation on the host and the tool surface.
#[derive(Clone)]
pub struct Bots {
    inner: Arc<Inner>,
}

struct Inner {
    workspace: WorkspaceHost,
    doc_host: DocHost,
    /// Git for spaces on this device (`project_git`).
    repos: Repos,
    /// Peer links for another device's git state; `None` offline.
    links: std::sync::Mutex<Option<Arc<cypher_rpc::LinkCache>>>,
    /// `<store>/bots`: one private folder per bot hosted here.
    root: PathBuf,
    /// `<store>/bots-index.sqlite`, kept current by the indexer task.
    index: Arc<index::SearchIndex>,
    indexer: std::sync::Mutex<Option<Indexer>>,
    /// Threads that received another user's bot's answer (§4.3).
    taint: taint::Taint,
    /// The work track's state (permission control, row edits).
    work: work::WorkShared,
    /// The bot network: the Edge client and the host loop's state (§11).
    network: Arc<network::Network>,
    /// Cancels the host loops (work, schedule, network) at shutdown.
    hosts_cancel: tokio_util::sync::CancellationToken,
    hosts: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// The scheduler's in-memory state (routines and recurring tasks).
    schedule: memory::ScheduleState,
    /// Result notices already in their chats (durable: `bots/notices.json`).
    notices: notice::NoticeState,
    /// The workspace chats' topics (docs/design/workspace-segments.md).
    topics: topics::TopicsState,
    /// Weak link to the memory service (attached by `Memory::new`).
    memory: std::sync::Mutex<Option<crate::memory::WeakMemory>>,
    /// Serializes concurrent `MigrateBot` requests on this host.
    migrate: tokio::sync::Mutex<()>,
}

struct Indexer {
    cancel: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Bots {
    pub fn new(workspace: WorkspaceHost, doc_host: DocHost, repos: Repos, root: PathBuf) -> Self {
        let index = index::SearchIndex::new(root.with_file_name("bots-index.sqlite"));
        let notices = notice::NoticeState::load(&root);
        Self {
            inner: Arc::new(Inner {
                workspace,
                doc_host,
                repos,
                links: Default::default(),
                root,
                index: Arc::new(index),
                indexer: Default::default(),
                taint: Default::default(),
                work: Default::default(),
                network: Default::default(),
                hosts_cancel: Default::default(),
                hosts: Default::default(),
                schedule: Default::default(),
                notices,
                topics: Default::default(),
                memory: Default::default(),
                migrate: Default::default(),
            }),
        }
    }

    /// Attach the memory service's weak handle (called by `Memory::new`).
    pub(crate) fn attach_memory(&self, memory: crate::memory::WeakMemory) {
        *lock(&self.inner.memory) = Some(memory);
    }

    /// Upgrade the memory service handle when live.
    pub(crate) fn memory(&self) -> Option<crate::memory::Memory> {
        lock(&self.inner.memory)
            .as_ref()
            .and_then(crate::memory::WeakMemory::upgrade)
    }

    /// Start keeping the search index current (needs a tokio runtime).
    /// Idempotent.
    pub fn start_indexer(&self) {
        let mut slot = lock(&self.inner.indexer);
        if slot.is_some() {
            return;
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(index::run(
            self.inner.index.clone(),
            self.inner.workspace.clone(),
            self.inner.doc_host.clone(),
            cancel.clone(),
        ));
        *slot = Some(Indexer { cancel, task });
    }

    /// Start the host loops that act on bot records: orchestrations, the
    /// scheduler and the network (needs a tokio runtime). Each track's
    /// `start_*` keeps its task with [`Bots::keep_host_task`].
    pub fn start_hosts(&self) {
        self.start_work_host();
        self.start_schedule_host();
        self.start_network_host();
        self.start_topics_host();
    }

    /// Keep a host loop's task so shutdown can wait for it.
    fn keep_host_task(&self, task: tokio::task::JoinHandle<()>) {
        lock(&self.inner.hosts).push(task);
    }

    /// Cancelled at shutdown: host loops end when it fires.
    fn hosts_cancelled(&self) -> tokio_util::sync::CancellationToken {
        self.inner.hosts_cancel.clone()
    }

    /// Stop the indexer and wait for it (a pass in flight finishes first).
    pub async fn shutdown(&self) {
        self.inner.hosts_cancel.cancel();
        let hosts: Vec<_> = lock(&self.inner.hosts).drain(..).collect();
        for task in hosts {
            let _ = task.await;
        }
        let indexer = lock(&self.inner.indexer).take();
        if let Some(indexer) = indexer {
            indexer.cancel.cancel();
            let _ = indexer.task.await;
        }
    }

    /// Bring the search index up to date now (tests and callers that just
    /// wrote rows). Returns the chats re-read.
    pub async fn index_now(&self) -> Result<usize, EngineError> {
        let mut total = 0;
        loop {
            let pass = index::pass(
                &self.inner.index,
                &self.inner.workspace,
                &self.inner.doc_host,
            )
            .await?;
            total += pass.indexed;
            if pass.remaining == 0 {
                return Ok(total);
            }
        }
    }

    /// Attach the peer link cache: `project_git` reads other devices' spaces
    /// through it.
    pub fn set_links(&self, links: Arc<cypher_rpc::LinkCache>) {
        *lock(&self.inner.links) = Some(links);
    }

    fn device_id(&self) -> &str {
        self.inner.workspace.device_id()
    }

    /// Create a bot hosted on THIS device: its folder, its chat and its row.
    pub fn create(&self, request: CreateBot) -> Result<Bot, EngineError> {
        let now = Utc::now();
        let bot = Bot {
            id: new_id(),
            name: request.name.trim().to_string(),
            icon: request.icon.filter(|s| !s.is_empty()),
            color: request.color.filter(|s| !s.is_empty()),
            host_device_id: self.device_id().to_string(),
            chat_id: new_id(),
            instructions: request
                .instructions
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            scope: request.scope,
            capabilities: request
                .capabilities
                .unwrap_or_else(cypher_proto::BotCapabilities::new_bot),
            paused: false,
            created_at: now,
            plans: request.plans,
            session_choice: {
                let mut choice = request.session_choice;
                choice.clamp();
                choice
            },
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        bot.validate().map_err(EngineError::Other)?;
        let folder = self.inner.root.join(&bot.id);
        create_private_dir(&folder)?;
        let mut config = ChatConfig {
            harness: HarnessId::Pi,
            model: None,
            reasoning: request.reasoning,
            model_options: Default::default(),
            sandbox: SandboxLevel::ReadOnly,
            computer_use: None,
        };
        let mut initial_choice = cypher_proto::SessionChoice {
            model: request
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string),
            thinking: None,
            fast: None,
        };
        initial_choice.clamp();
        initial_choice.apply(&mut config);
        let chat = Chat {
            id: bot.chat_id.clone(),
            device_id: bot.host_device_id.clone(),
            title: Some(bot.name.clone()),
            archived: false,
            pinned: false,
            cwd: Some(folder.to_string_lossy().into_owned()),
            branch: None,
            checkout_id: None,
            config: Some(config),
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            // Seen on birth: a new bot must not open with an unread badge.
            last_seen_at: Some(now),
            room_gen: Some(2),
            child: None,
            bot: Some(BotChat::owner(&bot.id)),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        };
        // Its chat is its first topic (docs/design/workspace-segments.md §4.2).
        let first = crate::host::workspace_host::record_fields(
            &Bots::first_row(&bot),
            crate::host::workspace_host::Fields::All,
        )?;
        self.inner
            .workspace
            .batch(|doc| -> Result<(), cypher_doc::DocError> {
                doc.upsert_chat(&chat)?;
                doc.upsert_bot(&bot)?;
                doc.put_record(cypher_proto::KIND_BOT_SEGMENTS, &bot.chat_id, first)
            })?;
        tracing::info!(bot = %bot.id, chat = %bot.chat_id, "bot created");
        Ok(bot)
    }

    /// Remove the folder of a bot hosted here (after its rows are gone).
    pub fn remove_folder(&self, bot_id: &str) {
        if bot_id.is_empty() || bot_id.contains(['/', '\\']) || bot_id.starts_with('.') {
            return;
        }
        let folder = self.inner.root.join(bot_id);
        if let Err(err) = std::fs::remove_dir_all(&folder)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(bot = %bot_id, error = %err, "could not remove the bot folder");
        }
    }
}

/// A private folder (memory passes run in one too).
pub(crate) fn make_private_dir(path: &Path) -> Result<(), EngineError> {
    create_private_dir(path)
}

fn create_private_dir(path: &Path) -> Result<(), EngineError> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The first line of [`turn_note`], so a re-dispatched turn never carries
/// it twice.
const TURN_NOTE_HEAD: &str = "[Cypher: where your plans stand now";

/// What an owner turn in a bot chat should know before it answers: where
/// the bot's plans stand. The conversation only shows a plan being proposed;
/// approval, progress and results happen in the work host, so without this
/// the bot reports a finished plan as still waiting. Plans awaiting approval
/// or running, and those that ended in the last day, newest first. `None`
/// for any other chat, or when there is nothing to say.
pub fn turn_note(workspace: &WorkspaceHost, chat: &Chat) -> Option<String> {
    let marker = chat.bot.as_ref()?;
    if !marker.is_main() || marker.origin != cypher_proto::BotOrigin::Owner {
        return None;
    }
    let now = cypher_proto::now_ms();
    let records = workspace.read_bot_records();
    let mut work: Vec<&cypher_proto::BotWork> = records
        .work_of(&marker.bot_id)
        .filter(|w| w.is_live() || w.ended_at.is_some_and(|at| now - at < 24 * 3_600_000))
        .collect();
    if work.is_empty() {
        return None;
    }
    work.sort_by_key(|w| std::cmp::Reverse(w.ended_at.or(w.started_at).unwrap_or(w.created_at)));
    let ago = |ms: i64| {
        tools::when(
            chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default(),
            chrono::Utc::now(),
        )
    };
    let mut lines = vec![format!(
        "{TURN_NOTE_HEAD} (status from Cypher, not your owner's words)]"
    )];
    for w in work.iter().take(8) {
        let (done, total) = w.progress();
        let state = match w.state {
            cypher_proto::WorkState::Proposed if w.awaiting_approval() => {
                "awaiting your owner's approval".to_string()
            }
            cypher_proto::WorkState::Proposed if w.is_delegate() => "starting".to_string(),
            cypher_proto::WorkState::Proposed => "approved, starting".to_string(),
            cypher_proto::WorkState::Running if w.is_delegate() => "running".to_string(),
            cypher_proto::WorkState::Running => format!("running, {done} of {total} steps done"),
            cypher_proto::WorkState::Done => format!("done {}", ago(w.ended_at.unwrap_or(now))),
            cypher_proto::WorkState::Failed => format!("failed {}", ago(w.ended_at.unwrap_or(now))),
            cypher_proto::WorkState::Stopped => {
                format!("stopped {}", ago(w.ended_at.unwrap_or(now)))
            }
            cypher_proto::WorkState::Cancelled => "cancelled by your owner".to_string(),
        };
        let mut line = format!("- \"{}\" (work {}): {state}", w.title, w.id);
        if let Some(result) = w.result.as_deref().filter(|_| !w.is_live()) {
            line.push_str(&format!(
                ". Result: {}",
                cypher_proto::clip(&result.replace('\n', " "), 400)
            ));
        }
        lines.push(line);
    }
    lines.push("Use get_work for the details.".to_string());
    Some(lines.join("\n"))
}

/// `prompt` with [`turn_note`] ahead of it, unless it already has one.
pub fn with_turn_note(note: &str, prompt: &str) -> String {
    if prompt.starts_with(TURN_NOTE_HEAD)
        || prompt.starts_with(topics::turn_block_head())
        || prompt.starts_with(topics::recall_block_head())
    {
        return prompt.to_string();
    }
    format!("{note}\n\n{prompt}")
}

/// Runtime slash commands an owner thread refuses: each would change the
/// run's tools or modes behind the bot tool allowlist.
pub const REFUSED_COMMANDS: [&str; 3] = ["scripts", "orchestrate", "goal"];

/// The one of [`REFUSED_COMMANDS`] the workspace's own chat runs: its
/// allowlist already names codemode, so `/scripts` only switches it off and
/// on again, never past the allowlist.
pub const OWNER_CHAT_COMMANDS: [&str; 1] = ["scripts"];

/// Refuse a bot thread's prompt that is a slash command it may not run:
/// one of [`REFUSED_COMMANDS`] in an owner thread (but
/// [`OWNER_CHAT_COMMANDS`] in the owner's chat), any command at all in a
/// routine or peer thread (§4.4). Ordinary chats run every command, and so
/// does a project routine's session: it runs as a plain session, not as the
/// bot (no allowlist to widen, its own level, goals allowed), the rule every
/// other bot check reads ([`cypher_proto::BotChat::is_bot_thread`]).
pub fn refuse_widening_command(chat: &Chat, prompt: &str) -> Result<(), EngineError> {
    let Some(marker) = chat.bot.as_ref().filter(|m| m.is_bot_thread()) else {
        return Ok(());
    };
    let Some(rest) = prompt.trim_start().strip_prefix('/') else {
        return Ok(());
    };
    let command = rest.split_whitespace().next().unwrap_or_default();
    match marker.origin {
        BotOrigin::Owner if !REFUSED_COMMANDS.contains(&command) => Ok(()),
        BotOrigin::Owner if marker.is_owner_chat() && OWNER_CHAT_COMMANDS.contains(&command) => {
            Ok(())
        }
        BotOrigin::Owner => Err(EngineError::Other(format!(
            "/{command} isn't available in a workspace chat."
        ))),
        BotOrigin::Routine | BotOrigin::Peer => Err(EngineError::Other(
            "Slash commands aren't available in this workspace thread.".into(),
        )),
    }
}

/// Recreate a bot chat's folder before a run spawns in it (a restored or
/// moved data directory may have lost it). Only a path that IS this bot's
/// folder (`…/bots/<bot id>`) is created.
pub fn ensure_folder_for_run(chat: &Chat, cwd: &str) {
    let Some(marker) = &chat.bot else {
        return;
    };
    let path = Path::new(cwd);
    let is_bot_folder = path
        .file_name()
        .is_some_and(|name| name == marker.bot_id.as_str())
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "bots");
    if is_bot_folder
        && !path.is_dir()
        && let Err(err) = create_private_dir(path)
    {
        tracing::warn!(bot = %marker.bot_id, error = %err, "could not recreate the bot folder");
    }
}
