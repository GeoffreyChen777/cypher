//! Workspace file access and mention search, jailed to a chat or space checkout
//! (or, for a workspace's own chat, a project its scope grants).

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::*;

const FILE_SEARCH_RPC_TIMEOUT: Duration = Duration::from_secs(6);
const FILE_SEARCH_FEATURED_PATHS: usize = 32;

pub(super) fn tool_file_path(call: &ToolCall) -> Option<&str> {
    match call {
        ToolCall::ReadFile { path }
        | ToolCall::WriteFile { path, .. }
        | ToolCall::EditFile { path, .. } => Some(path),
        ToolCall::ApplyPatch { path } | ToolCall::Search { path, .. } => path.as_deref(),
        ToolCall::Exec { .. }
        | ToolCall::Glob { .. }
        | ToolCall::WebFetch { .. }
        | ToolCall::WebSearch { .. }
        | ToolCall::Todo { .. }
        | ToolCall::Mcp { .. }
        | ToolCall::Unknown { .. } => None,
    }
}

/// How long one root of `ListChatFileRoots` may take to resolve; a project
/// on a dead mount is left out rather than holding up the list.
const ROOT_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);

impl EngineRpc {
    /// Resolve a mention-search root from synced workspace rows. A client may
    /// name an existing linked worktree for a new chat, but it is verified
    /// against the space repository before any filesystem walk begins.
    pub(super) async fn file_search_root(
        &self,
        p: &FileSearchParams,
    ) -> Result<std::path::PathBuf, RpcError> {
        if p.root_grant_id.is_some() {
            return Err(RpcError::Failed(
                "Read-only folder grants only allow reading files.".into(),
            ));
        }
        let local_device = self.doc_host.device_id();
        match (&p.chat_id, &p.space_id) {
            (Some(_), Some(_)) | (None, None) => Err(RpcError::BadParams(
                "SearchFiles needs exactly one of chatId or spaceId".into(),
            )),
            (Some(chat_id), None) => {
                if p.path.is_some() {
                    return Err(RpcError::BadParams(
                        "SearchFiles path applies only to a space".into(),
                    ));
                }
                self.chat_file_root(chat_id, p.root_space_id.as_deref())
                    .await
            }
            (None, Some(space_id)) => {
                if p.root_space_id.is_some() {
                    return Err(RpcError::BadParams(
                        "SearchFiles rootSpaceId applies only to a chat".into(),
                    ));
                }
                let space = self
                    .workspace
                    .space(space_id)
                    .map_err(failed)?
                    .ok_or_else(|| RpcError::Failed("space not found".into()))?;
                if space.device_id != local_device {
                    return Err(RpcError::Failed("space belongs to another device".into()));
                }
                let space_path = std::path::PathBuf::from(&space.path);
                let requested = p
                    .path
                    .as_deref()
                    .map_or_else(|| space_path.clone(), std::path::PathBuf::from);
                if let Some(requested) =
                    self.repos.workspace_checkout(&space_path, &requested).await
                {
                    Ok(requested)
                } else {
                    Err(RpcError::BadParams(
                        "SearchFiles path is not a workspace checkout".into(),
                    ))
                }
            }
        }
    }

    /// The folder a chat's file request addresses, canonical. Without
    /// `root_space_id` that is the chat's own folder: a session's checkout,
    /// or a workspace's private folder for the workspace's own chat. With
    /// it, the folder of that project, which only a workspace's own chat may
    /// name and only when its scope grants the project on this device.
    pub(super) async fn chat_file_root(
        &self,
        chat_id: &str,
        root_space_id: Option<&str>,
    ) -> Result<std::path::PathBuf, RpcError> {
        let chat = self.local_chat(chat_id)?;
        match root_space_id {
            None => self.default_file_root(&chat).await,
            Some(space_id) => {
                let bot = self.owner_workspace(&chat)?.ok_or_else(|| {
                    RpcError::Failed("rootSpaceId applies only to a workspace's own chat".into())
                })?;
                Ok(self.granted_project_root(&bot, &chat.id, space_id).await?.0)
            }
        }
    }

    /// A chat row hosted on this device.
    fn local_chat(&self, chat_id: &str) -> Result<cypher_proto::Chat, RpcError> {
        let chat = self
            .workspace
            .chat(chat_id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::Failed("chat not found".into()))?;
        if chat.device_id != self.doc_host.device_id() {
            return Err(RpcError::Failed("chat belongs to another device".into()));
        }
        Ok(chat)
    }

    /// The workspace `chat` is an open owner topic of, when that workspace is
    /// hosted here. Hidden threads (memory passes, routines, plans, peer
    /// answers), archived topics, forged rows without an open segment, and
    /// other devices' workspaces are not.
    fn owner_workspace(
        &self,
        chat: &cypher_proto::Chat,
    ) -> Result<Option<cypher_proto::Bot>, RpcError> {
        let _ = self.doc_host.device_id();
        Ok(crate::bots::topics::bot_for_owner_chat(
            &self.workspace,
            chat,
        ))
    }

    async fn default_file_root(
        &self,
        chat: &cypher_proto::Chat,
    ) -> Result<std::path::PathBuf, RpcError> {
        let cwd = chat
            .cwd
            .as_deref()
            .map(|cwd| std::path::PathBuf::from(expand_home(cwd)))
            .ok_or_else(|| RpcError::Failed("chat has no workspace folder".into()))?;
        if let Some(bot) = self.owner_workspace(chat)? {
            // Only the workspace's own private folder, however the row's
            // cwd was written.
            let folder = self
                .repos
                .canonical_dir(&self.bots()?.folder(&bot.id))
                .await;
            let cwd = self.repos.canonical_dir(&cwd).await;
            return match (folder, cwd) {
                (Some(folder), Some(cwd)) if folder == cwd => Ok(folder),
                _ => Err(RpcError::Failed(
                    "chat folder is not the workspace's folder".into(),
                )),
            };
        }
        let space_id = chat
            .space_id
            .as_deref()
            .ok_or_else(|| RpcError::Failed("chat has no workspace space".into()))?;
        let space = self
            .workspace
            .space(space_id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::Failed("chat workspace space not found".into()))?;
        if space.device_id != self.doc_host.device_id() {
            return Err(RpcError::Failed(
                "chat space belongs to another device".into(),
            ));
        }
        self.repos
            .workspace_checkout(std::path::Path::new(&space.path), &cwd)
            .await
            .ok_or_else(|| RpcError::Failed("chat folder is not a workspace checkout".into()))
    }

    /// If open topic `chat_id` has an isolated linked worktree recorded on its
    /// `BotSegment` for `repo_root`, return that worktree path.
    fn topic_worktree_override(
        &self,
        bot: &cypher_proto::Bot,
        chat_id: &str,
        repo_root: &Path,
    ) -> Option<PathBuf> {
        let seg = self
            .workspace
            .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, chat_id)?;
        if seg.bot_id != bot.id || seg.is_range() || seg.state != cypher_proto::SegmentState::Open {
            return None;
        }
        let wt = seg.worktree_path.as_deref()?;
        crate::bots::linked_worktree_for_repo(Path::new(wt), repo_root)
    }

    /// A project `bot` grants on this device, with its canonical folder
    /// (routed to the topic's isolated linked worktree when assigned).
    /// Unknown and ungranted projects answer alike.
    async fn granted_project_root(
        &self,
        bot: &cypher_proto::Bot,
        chat_id: &str,
        space_id: &str,
    ) -> Result<(std::path::PathBuf, cypher_proto::Space), RpcError> {
        let space = self
            .workspace
            .space(space_id)
            .map_err(failed)?
            .filter(|space| bot.scope.sees_space(&space.id))
            .ok_or_else(|| RpcError::Failed("project is not available to this workspace".into()))?;
        let Some(space) =
            crate::bots::granted_local_spaces(bot, vec![space], self.doc_host.device_id()).pop()
        else {
            return Err(RpcError::Failed(
                "project is on another device; open it from a session there".into(),
            ));
        };
        let root = self
            .repos
            .canonical_dir(std::path::Path::new(&space.path))
            .await
            .ok_or_else(|| RpcError::Failed("project folder is missing".into()))?;
        let effective = self
            .topic_worktree_override(bot, chat_id, &root)
            .unwrap_or(root);
        Ok((effective, space))
    }

    /// `ListChatFileRoots`: every folder the chat's file RPCs accept:
    /// 1. the chat's default root (if any),
    /// 2. granted local project roots (for a workspace's own chat),
    /// 3. persisted session-scoped read-only folder grants (for any chat).
    pub(super) async fn chat_file_roots(
        &self,
        chat_id: &str,
    ) -> Result<Vec<cypher_proto::ChatFileRoot>, RpcError> {
        let chat = self.local_chat(chat_id)?;
        let base = self.chat_base_file_roots(&chat).await?;
        self.chat_file_roots_from_base(&chat, base).await
    }

    async fn chat_base_file_roots(
        &self,
        chat: &cypher_proto::Chat,
    ) -> Result<Vec<cypher_proto::ChatFileRoot>, RpcError> {
        let bot = self.owner_workspace(chat)?;
        let mut roots = Vec::new();
        if let Ok(Ok(path)) =
            tokio::time::timeout(ROOT_RESOLVE_TIMEOUT, self.default_file_root(chat)).await
        {
            let name = match &bot {
                Some(bot) => bot.name.clone(),
                None => chat
                    .space_id
                    .as_deref()
                    .and_then(|id| self.workspace.space(id).ok().flatten())
                    .map(|space| space.display_name().to_string())
                    .unwrap_or_default(),
            };
            roots.push(cypher_proto::ChatFileRoot {
                space_id: None,
                grant_id: None,
                read_only: false,
                name,
                path: path.to_string_lossy().into_owned(),
                checkout_id: chat.checkout_id.clone(),
            });
        }
        let Some(bot) = bot else {
            return Ok(roots);
        };
        let spaces = self.workspace.read_spaces().map_err(failed)?;
        let mut projects = Vec::new();
        for space in crate::bots::granted_local_spaces(&bot, spaces, self.doc_host.device_id()) {
            let resolved = tokio::time::timeout(
                ROOT_RESOLVE_TIMEOUT,
                self.repos.canonical_dir(std::path::Path::new(&space.path)),
            )
            .await;
            let Ok(Some(path)) = resolved else { continue };
            let effective = self
                .topic_worktree_override(&bot, &chat.id, &path)
                .unwrap_or(path);
            projects.push(cypher_proto::ChatFileRoot {
                space_id: Some(space.id.clone()),
                grant_id: None,
                read_only: false,
                name: space.display_name().to_string(),
                path: effective.to_string_lossy().into_owned(),
                checkout_id: space.checkout_id.clone(),
            });
        }
        projects.sort_by_cached_key(|root| (root.name.to_lowercase(), root.path.clone()));
        roots.extend(projects);
        Ok(roots)
    }

    async fn chat_file_roots_from_base(
        &self,
        chat: &cypher_proto::Chat,
        mut roots: Vec<cypher_proto::ChatFileRoot>,
    ) -> Result<Vec<cypher_proto::ChatFileRoot>, RpcError> {
        let grants = self
            .doc_host
            .store()
            .list_chat_read_roots(&chat.id)
            .map_err(failed)?;
        if grants.is_empty() {
            return Ok(roots);
        }
        let worktrees_root = self.repos.worktrees_root();
        let base_count = roots.len();
        for grant in grants {
            let stored = PathBuf::from(&grant.path);
            let resolved =
                tokio::time::timeout(ROOT_RESOLVE_TIMEOUT, self.repos.canonical_dir(&stored)).await;
            let Ok(Some(canonical)) = resolved else {
                continue;
            };
            if canonical != stored {
                continue;
            }
            if validate_read_grant_dir_for_host(&canonical, None, Some(&worktrees_root)).is_err() {
                continue;
            }
            if roots[..base_count]
                .iter()
                .any(|base| path_is_or_under(&canonical, Path::new(&base.path)))
            {
                continue;
            }
            let path = canonical.to_string_lossy().into_owned();
            roots.push(cypher_proto::ChatFileRoot {
                space_id: None,
                grant_id: Some(grant.grant_id),
                read_only: true,
                name: folder_display_name(&path),
                path,
                checkout_id: None,
            });
        }
        Ok(roots)
    }

    /// Resolve a persisted session-scoped read-only grant for `(chat_id, grant_id)`.
    /// Cross-chat reuse is refused because lookup requires both `chat_id` and `grant_id`.
    pub(super) async fn chat_read_grant_root(
        &self,
        chat_id: &str,
        grant_id: &str,
    ) -> Result<PathBuf, RpcError> {
        let _chat = self.local_chat(chat_id)?;
        let grant = self
            .doc_host
            .store()
            .chat_read_root(chat_id, grant_id)
            .map_err(failed)?
            .ok_or_else(|| {
                RpcError::Failed("Folder access has not been granted for this chat.".into())
            })?;
        let stored = PathBuf::from(&grant.path);
        let canonical =
            tokio::time::timeout(ROOT_RESOLVE_TIMEOUT, self.repos.canonical_dir(&stored))
                .await
                .map_err(|_| RpcError::Failed("Granted folder could not be reached.".into()))?
                .filter(|resolved| resolved == &stored)
                .ok_or_else(|| RpcError::Failed("Granted folder is no longer available.".into()))?;
        let worktrees_root = self.repos.worktrees_root();
        validate_read_grant_dir_for_host(&canonical, None, Some(&worktrees_root))
            .map_err(RpcError::Failed)?;
        Ok(canonical)
    }

    /// `GrantChatReadRoot`: persist a session-scoped read-only directory grant
    /// on this host device and return the chat's updated `ListChatFileRoots`.
    pub(super) async fn grant_chat_read_root(
        &self,
        p: &GrantChatReadRootParams,
    ) -> Result<Vec<cypher_proto::ChatFileRoot>, RpcError> {
        let chat = self.local_chat(&p.chat_id)?;
        if p.path.trim().is_empty() || p.path.contains('\0') {
            return Err(RpcError::BadParams("Path is required.".into()));
        }
        let expanded = PathBuf::from(expand_home(&p.path));
        if !expanded.is_absolute() {
            return Err(RpcError::BadParams("Path must be an absolute path.".into()));
        }
        let target_dir = tokio::time::timeout(ROOT_RESOLVE_TIMEOUT, async {
            if let Some(dir) = self.repos.canonical_dir(&expanded).await {
                return Some(dir);
            }
            let parent = expanded.parent()?;
            self.repos.canonical_dir(parent).await
        })
        .await
        .map_err(|_| RpcError::Failed("Timed out resolving folder on this device.".into()))?
        .ok_or_else(|| RpcError::Failed("Folder does not exist on this device.".into()))?;

        let workspace_own_dir = match self.owner_workspace(&chat)? {
            Some(bot) => tokio::time::timeout(
                ROOT_RESOLVE_TIMEOUT,
                self.repos.canonical_dir(&self.bots()?.folder(&bot.id)),
            )
            .await
            .ok()
            .flatten(),
            None => None,
        };
        let worktrees_root = self.repos.worktrees_root();
        validate_read_grant_dir_for_host(
            &target_dir,
            workspace_own_dir.as_deref(),
            Some(&worktrees_root),
        )
        .map_err(RpcError::Failed)?;

        let base_roots = self.chat_base_file_roots(&chat).await?;
        let already_covered = base_roots
            .iter()
            .any(|root| path_is_or_under(&target_dir, Path::new(&root.path)));
        if !already_covered {
            let canonical_str = target_dir
                .to_str()
                .ok_or_else(|| RpcError::Failed("Folder path is not valid UTF-8.".into()))?;
            self.doc_host
                .store()
                .grant_chat_read_root(&p.chat_id, canonical_str)
                .map_err(failed)?;
        }
        self.chat_file_roots_from_base(&chat, base_roots).await
    }

    /// Most-recent-first paths the current chat actually touched, followed by
    /// files still changed in its checkout. The search worker validates and
    /// normalizes them against the resolved root before using them as ranking
    /// hints, so stale or out-of-workspace tool paths simply disappear.
    pub(super) fn featured_file_paths(&self, chat_id: &str) -> Vec<String> {
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        if let Ok(Some(Ok(entries))) = self
            .doc_host
            .read_local_readonly(chat_id, |doc| doc.read_entries())
        {
            for entry in entries.into_iter().rev() {
                for part in entry.parts.into_iter().rev() {
                    if let MessagePart::Tool { call, .. } = part
                        && let Some(path) = tool_file_path(&call)
                        && !path.trim().is_empty()
                        && seen.insert(path.to_string())
                    {
                        paths.push(path.to_string());
                        if paths.len() == FILE_SEARCH_FEATURED_PATHS {
                            break;
                        }
                    }
                }
                if paths.len() == FILE_SEARCH_FEATURED_PATHS {
                    break;
                }
            }
        }

        if let Ok(Some(chat)) = self.workspace.chat(chat_id) {
            let diffs = self.diff_sync.watch_diffs().borrow().clone();
            let diff = chat
                .checkout_id
                .as_deref()
                .and_then(|id| diffs.iter().find(|diff| diff.checkout_id == id))
                .or_else(|| {
                    // `diff.cwd` is a real canonical checkout root, so the row's
                    // `~` has to be expanded before it can ever match.
                    chat.cwd
                        .as_deref()
                        .map(expand_home)
                        .and_then(|cwd| diffs.iter().find(|diff| diff.cwd == cwd))
                });
            if let Some(diff) = diff {
                for file in &diff.files {
                    if paths.len() == FILE_SEARCH_FEATURED_PATHS {
                        break;
                    }
                    if seen.insert(file.path.clone()) {
                        paths.push(file.path.clone());
                    }
                }
            }
        }
        paths
    }
}

pub(super) async fn workspace_file(
    rpc: &EngineRpc,
    method: &str,
    params: Value,
) -> Result<RpcReply, RpcError> {
    use crate::git::workspace_files::Op;
    let p: WorkspaceFileParams = parse_params(params)?;
    if p.root_space_id.is_some() && p.root_grant_id.is_some() {
        return Err(RpcError::BadParams(
            "Specify at most one of rootSpaceId or rootGrantId.".into(),
        ));
    }
    if p.root_grant_id.is_some()
        && !matches!(
            method,
            methods::READ_WORKSPACE_FILE | methods::READ_WORKSPACE_FILE_CHUNK
        )
    {
        return Err(RpcError::Failed(
            "Read-only folder grants only allow reading files.".into(),
        ));
    }
    let needs = |value: Option<String>, what: &str| {
        value.ok_or_else(|| RpcError::BadParams(format!("{method} needs {what}")))
    };
    let op = match method {
        methods::LIST_WORKSPACE_FILES => Op::List,
        methods::READ_WORKSPACE_FILE => Op::ReadText,
        methods::WRITE_WORKSPACE_FILE => Op::ReplaceText(needs(p.text.clone(), "text")?),
        methods::READ_WORKSPACE_FILE_CHUNK => Op::ReadChunk { offset: p.offset },
        methods::CREATE_WORKSPACE_ENTRY => Op::Create {
            directory: p.directory,
        },
        methods::WRITE_WORKSPACE_FILE_CHUNK => Op::WriteChunk {
            offset: p.offset,
            data: needs(p.data.clone(), "data")?,
        },
        methods::MOVE_WORKSPACE_ENTRY => Op::Move {
            to: needs(p.to.clone(), "to")?,
        },
        methods::COPY_WORKSPACE_ENTRY => Op::Copy {
            to: needs(p.to.clone(), "to")?,
        },
        methods::DELETE_WORKSPACE_ENTRY => Op::Delete {
            permanent: p.permanent,
        },
        other => return Err(RpcError::UnknownMethod(other.to_string())),
    };
    // Copies and deletes walk whole trees; everything else is one entry.
    let limit = if matches!(op, Op::Copy { .. } | Op::Delete { .. }) {
        std::time::Duration::from_secs(120)
    } else {
        std::time::Duration::from_secs(8)
    };
    tokio::time::timeout(limit, async {
        let same_checkout = || -> Result<(), RpcError> {
            let chat = rpc
                .workspace
                .chat(&p.chat_id)
                .map_err(failed)?
                .ok_or_else(|| RpcError::Failed("chat not found".into()))?;
            if chat.device_id != rpc.doc_host.device_id()
                || chat.cwd.as_deref() != Some(p.cwd.as_str())
            {
                return Err(RpcError::Failed(
                    "chat device or checkout changed; reopen Files".into(),
                ));
            }
            Ok(())
        };
        same_checkout()?;
        let root = if let Some(grant_id) = p.root_grant_id.as_deref() {
            crate::git::workspace_files::validate_relative_file_path(&p.path).map_err(failed)?;
            let root = rpc.chat_read_grant_root(&p.chat_id, grant_id).await?;
            let target = root.join(&p.path);
            if crate::pi::permissions::matching_host_sensitive_pattern(&target, None).is_some() {
                return Err(RpcError::Failed(
                    "Sensitive files cannot be read from a granted folder.".into(),
                ));
            }
            root
        } else {
            rpc.chat_file_root(&p.chat_id, p.root_space_id.as_deref())
                .await?
        };
        same_checkout()?;
        let value = crate::git::workspace_files::run(root, p.path.clone(), op)
            .await
            .map_err(failed)?;
        same_checkout()?;
        RpcReply::value(&value)
    })
    .await
    .map_err(|_| RpcError::Failed("workspace file access timed out".into()))?
}

pub(super) async fn list_chat_file_roots(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let p: ChatParams = parse_params(params)?;
    RpcReply::value(&rpc.chat_file_roots(&p.chat_id).await?)
}

pub(super) async fn grant_chat_read_root(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let p: GrantChatReadRootParams = parse_params(params)?;
    RpcReply::value(&rpc.grant_chat_read_root(&p).await?)
}

pub(super) async fn search_files(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: FileSearchParams = parse_params(params)?;
    if p.query.chars().count() > 256 {
        return Err(RpcError::BadParams(
            "SearchFiles query must not exceed 256 characters".into(),
        ));
    }
    let matches = tokio::time::timeout(FILE_SEARCH_RPC_TIMEOUT, async {
        let root = rpc.file_search_root(&p).await?;
        let featured_paths = p
            .chat_id
            .as_deref()
            .filter(|_| p.query.is_empty())
            .map(|chat_id| rpc.featured_file_paths(chat_id))
            .unwrap_or_default();
        rpc.repos
            .search_files(root, p.query, featured_paths)
            .await
            .map_err(failed)
    })
    .await
    .map_err(|_| RpcError::Failed("file search timed out".into()))??;
    RpcReply::value(&matches)
}

fn folder_display_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    if cfg!(target_os = "macos") {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    } else {
        a == b
    }
}

fn path_eq(a: &Path, b: &Path) -> bool {
    let mut ai = a.components();
    let mut bi = b.components();
    loop {
        match (ai.next(), bi.next()) {
            (Some(ac), Some(bc)) => {
                if !component_eq(ac, bc) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn path_is_or_under(path: &Path, root: &Path) -> bool {
    let mut pi = path.components();
    for rc in root.components() {
        let Some(pc) = pi.next() else {
            return false;
        };
        if !component_eq(pc, rc) {
            return false;
        }
    }
    true
}

fn path_strictly_under(path: &Path, root: &Path) -> bool {
    path_is_or_under(path, root) && !path_eq(path, root)
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_or_under_any(target: &Path, roots: &[&str]) -> bool {
    roots.iter().any(|&raw| {
        let p = Path::new(raw);
        if path_is_or_under(target, p) {
            return true;
        }
        let canon = canonical_or_raw(p);
        canon != p && path_is_or_under(target, &canon)
    })
}

/// Strictly reject overly broad or sensitive directories from being granted as
/// session-scoped read-only roots (`GrantChatReadRoot`).
///
/// `canonical_dir` must already be an absolute canonical path. `home`,
/// `workspace_own_dir`, and `worktrees_root` are parameterized so unit tests
/// can validate every rule without touching the host's real home directory.
pub(super) fn validate_read_grant_dir(
    canonical_dir: &Path,
    home: &Path,
    workspace_own_dir: Option<&Path>,
    worktrees_root: Option<&Path>,
) -> Result<(), String> {
    if !canonical_dir.is_absolute() {
        return Err("Path must be an absolute path.".into());
    }
    if canonical_dir.parent().is_none() {
        return Err("Cannot grant access to the filesystem root.".into());
    }
    if canonical_dir.components().any(|c| {
        matches!(
            c,
            std::path::Component::Normal(name)
                if name.to_string_lossy().eq_ignore_ascii_case(".git")
        )
    }) {
        return Err("Cannot grant access to Git metadata.".into());
    }

    let canon_home = canonical_or_raw(home);
    let homes: Vec<&Path> = if canon_home != home {
        vec![canon_home.as_path(), home]
    } else {
        vec![home]
    };

    if homes.iter().any(|h| path_eq(canonical_dir, h)) {
        return Err(
            "Cannot grant access to the home folder. Grant a specific subfolder instead.".into(),
        );
    }

    if is_or_under_any(canonical_dir, &["/etc", "/private/etc"]) {
        return Err("Cannot grant access to system configuration folders.".into());
    }
    if is_or_under_any(canonical_dir, &["/System"]) {
        return Err("Cannot grant access to system folders.".into());
    }
    if is_or_under_any(canonical_dir, &["/var/db", "/private/var/db"]) {
        return Err("Cannot grant access to system database folders.".into());
    }
    if is_or_under_any(canonical_dir, &["/Library/Keychains"]) {
        return Err("Cannot grant access to Keychains.".into());
    }

    for h in &homes {
        if path_is_or_under(canonical_dir, &h.join("Library/Keychains")) {
            return Err("Cannot grant access to Keychains.".into());
        }
        for (sub, label) in [
            (".ssh", "~/.ssh"),
            (".gnupg", "~/.gnupg"),
            (".aws", "~/.aws"),
            (".kube", "~/.kube"),
        ] {
            if path_is_or_under(canonical_dir, &h.join(sub)) {
                return Err(format!("Cannot grant access to {label}."));
            }
        }
    }

    let canon_own = workspace_own_dir.map(canonical_or_raw);
    let in_workspace_own = workspace_own_dir.is_some_and(|own| {
        path_is_or_under(canonical_dir, own)
            || canon_own
                .as_deref()
                .is_some_and(|c| path_is_or_under(canonical_dir, c))
    });
    let canon_worktrees = worktrees_root.map(canonical_or_raw);
    for h in &homes {
        let cypher_dir = h.join(".cypher");
        if path_is_or_under(canonical_dir, &cypher_dir) {
            let default_wt = cypher_dir.join("worktrees");
            let in_default_wt = path_strictly_under(canonical_dir, &default_wt);
            let in_configured_wt = worktrees_root.is_some_and(|wt| {
                (path_is_or_under(wt, &cypher_dir) && path_strictly_under(canonical_dir, wt))
                    || canon_worktrees.as_deref().is_some_and(|c| {
                        path_is_or_under(c, &cypher_dir) && path_strictly_under(canonical_dir, c)
                    })
            });
            if !in_workspace_own && !in_default_wt && !in_configured_wt {
                return Err("Cannot grant access to Cypher's internal data folder.".into());
            }
        }
    }

    let own_ref = canon_own.as_deref().or(workspace_own_dir);
    for h in &homes {
        if crate::pi::permissions::matching_sensitive_pattern(canonical_dir, h, own_ref).is_some() {
            return Err("Cannot grant access to a sensitive folder.".into());
        }
    }

    Ok(())
}

fn validate_read_grant_dir_for_host(
    canonical_dir: &Path,
    workspace_own_dir: Option<&Path>,
    worktrees_root: Option<&Path>,
) -> Result<(), String> {
    let home = cypher_env::home_dir();
    validate_read_grant_dir(canonical_dir, &home, workspace_own_dir, worktrees_root)
}
