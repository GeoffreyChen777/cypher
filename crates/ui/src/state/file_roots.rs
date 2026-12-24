//! A chat's file roots ([`crate::files::roots`]) as a session context holds
//! them: fetched from the chat's host for both workspace chats and ordinary
//! coding sessions, updated immediately when a read-only folder grant is added
//! (`GrantChatReadRoot`), and paired with the writable root the owner last
//! picked (for workspace chats' Files and Git pickers). Session-scoped
//! `read_only` grants are exposed for link/image/preview resolution and never
//! appear in Files or Changes root pickers.

use std::borrow::Cow;

use cypher_proto::ChatFileRoot;
use cypher_rpc::RpcError;
use gpui::SharedString;

use super::*;
use crate::files::roots::{self, RootId};

/// The roots of the selected chat (workspace chat or ordinary session).
#[derive(Default)]
pub(super) struct ChatRoots {
    /// What the list was fetched for ([`roots::list_key`]).
    key: Option<String>,
    /// All roots returned by `ListChatFileRoots` / `GrantChatReadRoot`
    /// (default root, granted workspace projects, and `read_only` grants).
    /// `None` while the list is on its way.
    list: Option<Vec<ChatFileRoot>>,
    /// Writable/browsable roots (`!root.read_only`), exposed by
    /// [`AppState::file_roots`] for workspace Files and Git pickers.
    browsable: Option<Vec<ChatFileRoot>>,
    /// The chat the pick belongs to, and the pick (`None`: nothing picked).
    picked: Option<(String, RootId)>,
    /// Monotonic counter bumped whenever the cached roots update (an async
    /// `ListChatFileRoots` reply or a `GrantChatReadRoot` success).
    revision: u64,
    task: Option<Task<()>>,
}

/// The selected chat's roots as a surface sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRoots<'a> {
    /// A session, a hidden thread, or nothing selected: no roots to choose
    /// from (a session's Files and Git use its checkout as before).
    None,
    /// A workspace's own chat whose list is on its way.
    Loading,
    /// A workspace's own chat: its folder first, then the granted projects.
    Ready(&'a [ChatFileRoot]),
}

impl AppState {
    /// Whether the selected chat is a workspace's own chat (including any open
    /// parallel topic).
    pub fn workspace_chat_selected(&self) -> bool {
        self.selected_chat_row().is_some_and(|chat| {
            roots::is_open_workspace_chat(chat, &self.bots, &self.bot_records.segments)
        })
    }

    pub fn file_roots(&self) -> FileRoots<'_> {
        if !self.workspace_chat_selected() {
            return FileRoots::None;
        }
        match &self.chat_roots.browsable {
            Some(list) if self.chat_roots.key == self.roots_key() => FileRoots::Ready(list),
            _ => FileRoots::Loading,
        }
    }

    /// All file roots cached for the selected chat (both workspace chats and
    /// ordinary sessions), including persisted `read_only` folder grants.
    /// `None` while the list is in flight or when no chat with a folder is
    /// selected.
    pub fn all_file_roots(&self) -> Option<&[ChatFileRoot]> {
        let key = self.roots_key()?;
        (self.chat_roots.key.as_deref() == Some(key.as_str()))
            .then_some(self.chat_roots.list.as_deref())
            .flatten()
    }

    /// Whether a `ListChatFileRoots` RPC is currently in flight for the
    /// selected chat.
    pub fn file_roots_loading(&self) -> bool {
        self.chat_roots.task.is_some()
    }

    /// Advances whenever the selected chat's cached file roots update (async
    /// `ListChatFileRoots` completion or `GrantChatReadRoot` success).
    pub fn file_roots_revision(&self) -> u64 {
        self.chat_roots.revision
    }

    fn roots_pick(&self) -> Option<&RootId> {
        let chat = self.selected_chat.as_deref()?;
        self.chat_roots
            .picked
            .as_ref()
            .filter(|(picked_for, _)| picked_for == chat)
            .map(|(_, pick)| pick)
    }

    /// The root the owner picked for the selected chat, if any (what a
    /// session's docks remember; `Some(None)`: the workspace's own folder).
    pub fn file_root_pick(&self) -> Option<&RootId> {
        self.roots_pick()
    }

    /// The listed writable root `id` names, while the list is in.
    pub fn listed_root(&self, id: &RootId) -> Option<&ChatFileRoot> {
        match self.file_roots() {
            FileRoots::Ready(list) => list
                .iter()
                .find(|root| !root.read_only && root.space_id == *id),
            _ => None,
        }
    }

    /// The root the Files surface shows (see [`roots::pick`]).
    pub fn files_root(&self) -> Option<&ChatFileRoot> {
        match self.file_roots() {
            FileRoots::Ready(list) => roots::pick(list, self.roots_pick(), |_| true),
            _ => None,
        }
    }

    /// The root the Git surfaces show: the pick when it is a checkout, else
    /// the first granted checkout.
    pub fn git_root(&self) -> Option<&ChatFileRoot> {
        match self.file_roots() {
            FileRoots::Ready(list) => {
                roots::pick(list, self.roots_pick(), |root| self.root_has_git(root))
            }
            _ => None,
        }
    }

    /// The roots Git may show: the checkouts among them.
    pub fn git_roots(&self) -> Vec<&ChatFileRoot> {
        match self.file_roots() {
            FileRoots::Ready(list) => list.iter().filter(|root| self.root_has_git(root)).collect(),
            _ => Vec::new(),
        }
    }

    /// What Git's header names: the checkouts to choose from and the one it
    /// shows, whenever the chat has more than one root. With a single
    /// checkout among them the header still names it (without a menu): Git
    /// may show another project than Files' pick, and never silently.
    /// `None` for a session, or a chat with one root.
    pub fn git_root_choice(&self) -> Option<(Vec<ChatFileRoot>, ChatFileRoot)> {
        let FileRoots::Ready(list) = self.file_roots() else {
            return None;
        };
        if list.len() < 2 {
            return None;
        }
        let shown = self.git_root()?.clone();
        Some((self.git_roots().into_iter().cloned().collect(), shown))
    }

    /// A known checkout, or a project its host found git in (never a
    /// session-scoped `read_only` folder grant).
    pub fn root_has_git(&self, root: &ChatFileRoot) -> bool {
        !root.read_only
            && (root.checkout_id.is_some()
                || root
                    .space_id
                    .as_deref()
                    .and_then(|id| self.space_row(id))
                    .is_some_and(|space| space.git_detected))
    }

    /// Show `root` in the selected workspace chat's Files and Git.
    pub fn pick_file_root(&mut self, root: RootId, cx: &mut Context<Self>) {
        let Some(chat) = self.selected_chat.clone() else {
            return;
        };
        let next = Some((chat, root));
        if self.chat_roots.picked != next {
            self.chat_roots.picked = next;
            cx.notify();
        }
    }

    /// The selected chat as the Git surfaces see it: a session as it is; a
    /// workspace's own chat at its Git root ([`Self::chat_at_root`]), or
    /// `None` while it has no checkout to show.
    pub fn git_chat_row(&self) -> Option<Cow<'_, Chat>> {
        let chat = self.selected_chat_row()?;
        if !roots::is_open_workspace_chat(chat, &self.bots, &self.bot_records.segments) {
            return Some(Cow::Borrowed(chat));
        }
        self.git_root()
            .map(|root| Cow::Owned(self.chat_at_root(chat, root)))
    }

    /// `chat` re-aimed at `root`: its folder, checkout and project, so the
    /// diff stream resolves the project's checkout (by checkout id, else by
    /// folder) and the path-addressed git calls go there. The branch is the
    /// checkout's, which the chat row does not know.
    pub fn chat_at_root(&self, chat: &Chat, root: &ChatFileRoot) -> Chat {
        Chat {
            cwd: Some(root.path.clone()),
            checkout_id: root.checkout_id.clone().or_else(|| {
                root.space_id
                    .as_deref()
                    .and_then(|id| self.space_row(id))
                    .and_then(|space| space.checkout_id.clone())
            }),
            space_id: root.space_id.clone(),
            branch: None,
            ..chat.clone()
        }
    }

    fn roots_key(&self) -> Option<String> {
        let chat = self.selected_chat_row()?;
        roots::list_key_with_segments(chat, &self.bots, &self.bot_records.segments, &self.spaces)
    }

    fn apply_file_roots(&mut self, key: Option<String>, list: Vec<ChatFileRoot>) {
        let browsable = list
            .iter()
            .filter(|root| !root.read_only)
            .cloned()
            .collect();
        self.chat_roots.key = key;
        self.chat_roots.list = Some(list);
        self.chat_roots.browsable = Some(browsable);
        self.chat_roots.task = None;
        self.chat_roots.revision = self.chat_roots.revision.wrapping_add(1);
    }

    pub(super) fn clear_file_roots_cache(&mut self) {
        self.chat_roots.list = None;
        self.chat_roots.browsable = None;
        self.chat_roots.task = None;
    }

    /// Persist a session-scoped read-only folder grant on the chat's host
    /// (`GrantChatReadRoot`), immediately updating the cached roots and
    /// notifying subscribers on success.
    pub fn grant_chat_read_root(
        &mut self,
        chat_id: String,
        path: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<ChatFileRoot>, SharedString>> {
        let Some(engine) = self.engine.clone() else {
            return Task::ready(Err("Could not reach the session's device.".into()));
        };
        let Some(chat) = self.chats.iter().find(|c| c.id == chat_id).cloned() else {
            return Task::ready(Err("Session not found.".into()));
        };
        let mut params = serde_json::Map::new();
        params.insert("chatId".into(), chat.id.clone().into());
        params.insert("path".into(), path.into());
        if self.local_device_id.as_deref() != Some(chat.device_id.as_str()) {
            params.insert("targetDeviceId".into(), chat.device_id.clone().into());
        }
        let expected_key = self.roots_key();
        cx.spawn(async move |this, cx| {
            let result = crate::files::call_with_retry(
                &engine,
                methods::GRANT_CHAT_READ_ROOT,
                serde_json::Value::Object(params),
                cx,
            )
            .await
            .and_then(|value| {
                serde_json::from_value::<Vec<ChatFileRoot>>(value)
                    .map_err(|e| RpcError::Failed(e.to_string()))
            });
            match result {
                Ok(roots) => {
                    this.update(cx, |this, cx| {
                        if this.selected_chat.as_deref() == Some(chat_id.as_str())
                            && this.roots_key() == expected_key
                        {
                            this.apply_file_roots(expected_key, roots.clone());
                            cx.notify();
                        }
                    })
                    .ok();
                    Ok(roots)
                }
                Err(err) => Err(crate::files::rpc_message(&err)),
            }
        })
    }

    /// Fetch the selected chat's roots (for both workspace chats and ordinary
    /// coding sessions) when what decides them changed (session contexts only:
    /// a tile's surfaces read them). An older host engine has no
    /// `ListChatFileRoots`: the chat's own folder stands alone.
    pub(super) fn sync_file_roots(&mut self, cx: &mut Context<Self>) {
        if self.parent.is_none() {
            return;
        }
        let key = self.roots_key();
        if key == self.chat_roots.key
            && (key.is_none()
                || self.chat_roots.list.is_some()
                || self.chat_roots.task.is_some()
                || self.engine.is_none())
        {
            return;
        }
        self.chat_roots.key = key.clone();
        self.chat_roots.list = None;
        self.chat_roots.browsable = None;
        self.chat_roots.task = None;
        let (Some(key), Some(engine), Some(chat)) =
            (key, self.engine.clone(), self.selected_chat_row().cloned())
        else {
            return;
        };
        let is_workspace =
            roots::is_open_workspace_chat(&chat, &self.bots, &self.bot_records.segments);
        let name = if is_workspace {
            let bot_id = chat.bot.as_ref().map(|m| m.bot_id.as_str());
            self.bots
                .iter()
                .find(|bot| Some(bot.id.as_str()) == bot_id || bot.chat_id == chat.id)
                .map(|bot| bot.name.clone())
                .unwrap_or_default()
        } else {
            chat.space_id
                .as_deref()
                .and_then(|id| self.space_row(id))
                .map(|space| space.display_name().to_string())
                .unwrap_or_default()
        };
        let fallback = if is_workspace || chat.space_id.is_some() {
            roots::fallback_roots(&chat, &name)
        } else {
            Vec::new()
        };
        let mut params = serde_json::Map::new();
        params.insert("chatId".into(), chat.id.clone().into());
        if self.local_device_id.as_deref() != Some(chat.device_id.as_str()) {
            params.insert("targetDeviceId".into(), chat.device_id.clone().into());
        }
        self.chat_roots.task = Some(cx.spawn(async move |this, cx| {
            let result = crate::files::call_with_retry(
                &engine,
                methods::LIST_CHAT_FILE_ROOTS,
                serde_json::Value::Object(params),
                cx,
            )
            .await
            .and_then(|value| {
                serde_json::from_value::<Vec<ChatFileRoot>>(value)
                    .map_err(|e| RpcError::Failed(e.to_string()))
            });
            this.update(cx, |this, cx| {
                if this.chat_roots.key.as_deref() != Some(key.as_str()) {
                    return;
                }
                let list = listed_roots_or(result, fallback);
                this.apply_file_roots(Some(key), list);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Tests: pick a root (`None`: the workspace's folder).
    #[cfg(test)]
    pub fn chat_roots_pick_for_test(&mut self, space_id: Option<&str>) {
        self.chat_roots.picked = self
            .selected_chat
            .clone()
            .map(|chat| (chat, space_id.map(str::to_owned)));
    }

    /// Tests: the selected chat's roots as if listed.
    #[cfg(test)]
    pub fn set_file_roots_for_test(&mut self, list: Vec<ChatFileRoot>) {
        let key = self.roots_key();
        self.apply_file_roots(key, list);
    }
}

/// The roots a `ListChatFileRoots` reply leaves: the list as answered;
/// `fallback` when the host's engine predates the call (or the call failed,
/// or listed nothing).
fn listed_roots_or(
    reply: Result<Vec<ChatFileRoot>, RpcError>,
    fallback: Vec<ChatFileRoot>,
) -> Vec<ChatFileRoot> {
    match reply {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => fallback,
        Err(err) => {
            if !matches!(err, RpcError::UnknownMethod(_)) {
                tracing::debug!(error = %err, "file roots: list failed");
            }
            fallback
        }
    }
}

#[cfg(test)]
fn listed_roots(
    reply: Result<Vec<ChatFileRoot>, RpcError>,
    chat: &Chat,
    name: &str,
) -> Vec<ChatFileRoot> {
    listed_roots_or(reply, roots::fallback_roots(chat, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_engine_leaves_the_workspace_folder() {
        let chat = Chat {
            cwd: Some("/data/bots/b".into()),
            ..crate::test_fixtures::chat()
        };
        let own = |path: &str| ChatFileRoot {
            space_id: None,
            grant_id: None,
            read_only: false,
            name: "Billing".into(),
            path: path.into(),
            checkout_id: None,
        };
        let old = listed_roots(
            Err(RpcError::UnknownMethod("ListChatFileRoots".into())),
            &chat,
            "Billing",
        );
        assert_eq!(old, vec![own("/data/bots/b")]);
        assert_eq!(listed_roots(Ok(Vec::new()), &chat, "Billing"), old);
        let listed = vec![
            own("/private/data/bots/b"),
            ChatFileRoot {
                space_id: Some("api".into()),
                grant_id: None,
                read_only: false,
                name: "api".into(),
                path: "/src/api".into(),
                checkout_id: None,
            },
        ];
        assert_eq!(listed_roots(Ok(listed.clone()), &chat, "Billing"), listed);
    }

    #[test]
    fn read_only_grants_stay_out_of_pickers_and_bump_revision() {
        let mut state = AppState::new();
        state.bots = vec![crate::test_fixtures::bot()];
        state.chats.push(Chat {
            id: "bot-chat".into(),
            cwd: Some("/data/bots/b".into()),
            bot: Some(cypher_proto::BotChat::owner("b")),
            ..crate::test_fixtures::chat()
        });
        state.selected_chat = Some("bot-chat".into());
        let rev0 = state.file_roots_revision();

        let own = ChatFileRoot {
            space_id: None,
            grant_id: None,
            read_only: false,
            name: "Bot".into(),
            path: "/data/bots/b".into(),
            checkout_id: None,
        };
        let grant = ChatFileRoot {
            space_id: None,
            grant_id: Some("grant-1".into()),
            read_only: true,
            name: "tmp".into(),
            path: "/private/tmp".into(),
            checkout_id: Some("co-ignored".into()),
        };
        state.set_file_roots_for_test(vec![own.clone(), grant.clone()]);
        assert_ne!(state.file_roots_revision(), rev0);

        // `all_file_roots` includes the read_only grant, while every picker
        // API (`file_roots`, `files_root`, `git_root`, `git_roots`,
        // `git_root_choice`, `listed_root`) strictly excludes it.
        assert_eq!(state.all_file_roots().unwrap().len(), 2);
        assert_eq!(
            state.file_roots(),
            FileRoots::Ready(std::slice::from_ref(&own))
        );
        assert_eq!(state.files_root(), Some(&own));
        assert_eq!(state.listed_root(&None), Some(&own));
        assert!(!state.root_has_git(&grant));
        assert!(state.git_root().is_none());
        assert!(state.git_roots().is_empty());
        assert!(state.git_root_choice().is_none());

        // Ordinary session with read_only grant keeps `file_roots() == None`
        // (no Files/Changes root picker) while exposing grants via `all_file_roots`.
        let mut session = AppState::new();
        session.chats.push(Chat {
            id: "c1".into(),
            cwd: Some("/work/repo".into()),
            space_id: Some("s1".into()),
            ..crate::test_fixtures::chat()
        });
        session.selected_chat = Some("c1".into());
        session.set_file_roots_for_test(vec![
            ChatFileRoot {
                space_id: None,
                grant_id: None,
                read_only: false,
                name: "repo".into(),
                path: "/work/repo".into(),
                checkout_id: Some("co-1".into()),
            },
            grant,
        ]);
        assert_eq!(session.file_roots(), FileRoots::None);
        assert!(session.files_root().is_none());
        assert!(session.git_root_choice().is_none());
        assert_eq!(session.all_file_roots().unwrap().len(), 2);
    }
}
