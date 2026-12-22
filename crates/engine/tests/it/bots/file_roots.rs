//! A workspace's own chat opening files and git state beyond its private
//! folder: the projects its scope grants on its host (`ListChatFileRoots`,
//! the file RPCs' `rootSpaceId`, the diff watch), and nothing for anyone
//! else.

use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use cypher_engine::EngineCore;
use cypher_proto::{
    Bot, BotChat, BotOrigin, BotScope, BotThread, Chat, ChatFileRoot, MemoryChat, MemoryScope,
    ProjectGrant,
};
use cypher_rpc::{RpcClient, methods};

/// Projects: `granted` (git, with a dirty file), `secret` (git, not granted),
/// and `remote` (granted, but another device's). No project has a session.
struct Rig {
    core: EngineCore,
    client: RpcClient,
    bot: Bot,
    /// The workspace chat's own `cwd`, as its row has it.
    cwd: String,
    granted: PathBuf,
    secret: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let core = support::assemble_mock(&tmp.path().join("data"));
    let client = cypher_rpc::memory_client(core.rpc_service());
    let granted = tmp.path().join("granted");
    let secret = tmp.path().join("secret");
    for (id, dir) in [("sp-granted", &granted), ("sp-secret", &secret)] {
        support::init_repo(dir, "one\n").await;
        core.workspace
            .create_space(id, &core.device_id, dir.to_str().unwrap(), None, true)
            .unwrap();
    }
    std::fs::write(granted.join("a.txt"), "one\nedited\n").unwrap();
    std::fs::write(granted.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::write(secret.join("plans.txt"), "secret plans\n").unwrap();
    core.workspace
        .create_space(
            "sp-remote",
            "other-device",
            granted.to_str().unwrap(),
            None,
            true,
        )
        .unwrap();
    let value = client
        .call(
            methods::CREATE_BOT,
            serde_json::json!({
                "targetDeviceId": core.device_id,
                "name": "Billing",
                "scope": BotScope {
                    projects: ProjectGrant::Selected {
                        space_ids: vec!["sp-granted".into(), "sp-remote".into()],
                    },
                    ..Default::default()
                },
            }),
        )
        .await
        .expect("CreateBot");
    let bot: Bot = serde_json::from_value(value).unwrap();
    let cwd = core
        .workspace
        .chat(&bot.chat_id)
        .unwrap()
        .unwrap()
        .cwd
        .unwrap();
    Rig {
        core,
        client,
        bot,
        cwd,
        granted,
        secret,
        _tmp: tmp,
    }
}

impl Rig {
    async fn call(
        &self,
        method: &str,
        chat_id: &str,
        root: Option<&str>,
        path: &str,
    ) -> Result<serde_json::Value, cypher_rpc::RpcError> {
        let cwd = self
            .core
            .workspace
            .chat(chat_id)
            .unwrap()
            .and_then(|chat| chat.cwd)
            .unwrap_or_default();
        let mut params = serde_json::json!({ "chatId": chat_id, "cwd": cwd, "path": path });
        if let Some(root) = root {
            params["rootSpaceId"] = root.into();
        }
        self.client.call(method, params).await
    }

    async fn roots(&self, chat_id: &str) -> Vec<ChatFileRoot> {
        let value = self
            .client
            .call(
                methods::LIST_CHAT_FILE_ROOTS,
                serde_json::json!({ "chatId": chat_id }),
            )
            .await
            .expect("ListChatFileRoots");
        serde_json::from_value(value).expect("roots")
    }

    /// A project-less chat hosted here in the workspace's folder, as `edit`
    /// marks it (a hidden thread, a memory pass, a forged row).
    fn thread(&self, chat_id: &str, edit: impl FnOnce(&mut Chat)) {
        self.core
            .workspace
            .create_chat(
                chat_id,
                None,
                Some(&self.core.device_id),
                None,
                Some(self.cwd.clone()),
            )
            .unwrap();
        let mut chat = self.core.workspace.chat(chat_id).unwrap().unwrap();
        edit(&mut chat);
        self.core.workspace.import_chat_row(&chat).unwrap();
    }
}

fn canonical(path: impl AsRef<Path>) -> String {
    std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn names(listing: &serde_json::Value) -> Vec<String> {
    listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspace_chat_lists_its_folder_then_its_granted_local_projects() {
    let rig = rig().await;
    let roots = rig.roots(&rig.bot.chat_id).await;
    assert_eq!(
        roots,
        [
            ChatFileRoot {
                space_id: None,
                grant_id: None,
                read_only: false,
                name: "Billing".into(),
                path: canonical(&rig.cwd),
                checkout_id: None,
            },
            ChatFileRoot {
                space_id: Some("sp-granted".into()),
                grant_id: None,
                read_only: false,
                name: "granted".into(),
                path: canonical(&rig.granted),
                checkout_id: rig
                    .core
                    .workspace
                    .space("sp-granted")
                    .unwrap()
                    .unwrap()
                    .checkout_id,
            },
        ],
        "the ungranted project and the other device's are left out"
    );

    // A session lists its own checkout and nothing else.
    rig.core
        .workspace
        .create_chat("session", Some("sp-secret"), None, None, None)
        .unwrap();
    let session = rig.roots("session").await;
    assert_eq!(session.len(), 1, "{session:?}");
    assert_eq!(session[0].space_id, None);
    assert_eq!(session[0].name, "secret");
    assert_eq!(session[0].path, canonical(&rig.secret));
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_root_still_serves_sessions_and_now_the_workspace_folder() {
    let rig = rig().await;
    rig.core
        .workspace
        .create_chat("session", Some("sp-secret"), None, None, None)
        .unwrap();
    let listing = rig
        .call(methods::LIST_WORKSPACE_FILES, "session", None, "")
        .await
        .expect("a session lists its checkout");
    assert!(names(&listing).contains(&"plans.txt".to_string()));

    std::fs::write(Path::new(&rig.cwd).join("notes.md"), "# notes\n").unwrap();
    let own = rig
        .call(methods::LIST_WORKSPACE_FILES, &rig.bot.chat_id, None, "")
        .await
        .expect("the workspace chat lists its own folder");
    assert_eq!(names(&own), ["notes.md"]);
    let read = rig
        .call(
            methods::READ_WORKSPACE_FILE,
            &rig.bot.chat_id,
            None,
            "notes.md",
        )
        .await
        .expect("and reads in it");
    assert_eq!(read["text"], "# notes\n");

    // The row's cwd must still be the workspace's own folder.
    let mut chat = rig.core.workspace.chat(&rig.bot.chat_id).unwrap().unwrap();
    chat.cwd = Some(rig.secret.to_string_lossy().into_owned());
    rig.core.workspace.import_chat_row(&chat).unwrap();
    let err = rig
        .call(methods::LIST_WORKSPACE_FILES, &rig.bot.chat_id, None, "")
        .await
        .expect_err("a retargeted workspace chat reads nothing");
    assert!(err.to_string().contains("workspace's folder"), "{err}");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_granted_project_root_lists_reads_writes_searches_and_shows_git() {
    let rig = rig().await;
    let chat = rig.bot.chat_id.clone();
    let root = Some("sp-granted");

    let listing = rig
        .call(methods::LIST_WORKSPACE_FILES, &chat, root, "")
        .await
        .expect("list the granted project");
    let listed = names(&listing);
    assert!(listed.contains(&"a.txt".to_string()), "{listed:?}");
    assert!(!listed.contains(&".git".to_string()), "{listed:?}");
    let read = rig
        .call(methods::READ_WORKSPACE_FILE, &chat, root, "a.txt")
        .await
        .expect("read in it");
    assert_eq!(read["text"], "one\nedited\n");
    let mut write = serde_json::json!({
        "chatId": chat, "cwd": rig.cwd, "path": "a.txt",
        "rootSpaceId": "sp-granted", "text": "one\nsaved\n",
    });
    rig.client
        .call(methods::WRITE_WORKSPACE_FILE, write.take())
        .await
        .expect("save in it");
    assert_eq!(
        std::fs::read_to_string(rig.granted.join("a.txt")).unwrap(),
        "one\nsaved\n"
    );
    let found = rig
        .client
        .call(
            methods::SEARCH_FILES,
            serde_json::json!({ "chatId": chat, "rootSpaceId": "sp-granted", "query": "a.txt" }),
        )
        .await
        .expect("search in it");
    assert_eq!(found[0]["path"], "a.txt");

    // Git: the path-addressed RPCs take the listed root as their cwd, and the
    // working-tree watch follows the project although no session is in it.
    let path = rig.roots(&chat).await[1].path.clone();
    let diff = rig
        .client
        .call(
            methods::GET_CHECKOUT_DIFF,
            serde_json::json!({ "cwd": path }),
        )
        .await
        .expect("GetCheckoutDiff");
    assert!(diff["patch"].as_str().unwrap().contains("+saved"), "{diff}");
    let history = rig
        .client
        .call(
            methods::LIST_GIT_HISTORY,
            serde_json::json!({ "cwd": path }),
        )
        .await
        .expect("ListGitHistory");
    assert_eq!(history["commits"][0]["subject"], "initial");

    rig.core.diff_sync.reconcile_now().await;
    let mut diffs = rig.core.diff_sync.watch_diffs();
    let watched = support::within("the granted project's diff is published", async {
        loop {
            if let Some(diff) = diffs.borrow_and_update().iter().find(|d| d.cwd == path) {
                break diff.clone();
            }
            diffs.changed().await.expect("watch alive");
        }
    })
    .await;
    assert!(watched.patch.contains("+saved"));
    let secret = canonical(&rig.secret);
    assert!(
        !diffs.borrow().iter().any(|d| d.cwd == secret),
        "an ungranted project without sessions is not watched"
    );
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_roots_are_refused() {
    let rig = rig().await;
    let chat = rig.bot.chat_id.clone();
    let refused = |result: Result<serde_json::Value, cypher_rpc::RpcError>, what: &str| {
        let err = result.expect_err(what).to_string();
        assert!(!err.is_empty(), "{what}");
        err
    };

    let err = refused(
        rig.call(
            methods::READ_WORKSPACE_FILE,
            &chat,
            Some("sp-secret"),
            "plans.txt",
        )
        .await,
        "an ungranted project",
    );
    assert!(err.contains("not available"), "{err}");
    let err = refused(
        rig.call(
            methods::LIST_WORKSPACE_FILES,
            &chat,
            Some("no-such-space"),
            "",
        )
        .await,
        "an unknown project",
    );
    assert!(err.contains("not available"), "{err}");
    let err = refused(
        rig.call(methods::LIST_WORKSPACE_FILES, &chat, Some("sp-remote"), "")
            .await,
        "a granted project on another device",
    );
    assert!(err.contains("another device"), "{err}");
    let secret = rig.secret.to_string_lossy().into_owned();
    for root in [secret.as_str(), "/", "/etc", "../secret"] {
        refused(
            rig.call(methods::LIST_WORKSPACE_FILES, &chat, Some(root), "")
                .await,
            "a path is no root",
        );
    }
    refused(
        rig.client
            .call(
                methods::SEARCH_FILES,
                serde_json::json!({ "chatId": chat, "rootSpaceId": "sp-secret", "query": "plans" }),
            )
            .await,
        "search in an ungranted project",
    );
    // An unknown `root` field is no root at all: the request stays in the
    // workspace's own folder.
    let own = rig
        .client
        .call(
            methods::LIST_WORKSPACE_FILES,
            serde_json::json!({ "chatId": chat, "cwd": rig.cwd, "path": "", "root": secret }),
        )
        .await
        .expect("the default root");
    assert!(names(&own).is_empty(), "{own}");

    // A scope edit applies to the next request.
    support::mutate(
        &rig.core,
        serde_json::json!({
            "op": "updateBot", "botId": rig.bot.id, "name": "Billing",
            "scope": BotScope::default(),
        }),
    )
    .await;
    refused(
        rig.call(methods::LIST_WORKSPACE_FILES, &chat, Some("sp-granted"), "")
            .await,
        "a project the scope no longer grants",
    );
    assert_eq!(rig.roots(&chat).await.len(), 1);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_root_keeps_the_file_browser_rules() {
    let rig = rig().await;
    let chat = rig.bot.chat_id.clone();
    let root = Some("sp-granted");
    let outside = rig.secret.join("plans.txt");
    std::os::unix::fs::symlink(&outside, rig.granted.join("leak.txt")).unwrap();
    std::os::unix::fs::symlink(&rig.secret, rig.granted.join("linked")).unwrap();

    for path in [
        "leak.txt",
        "linked/plans.txt",
        "../secret/plans.txt",
        "/etc/hosts",
    ] {
        assert!(
            rig.call(methods::READ_WORKSPACE_FILE, &chat, root, path)
                .await
                .is_err(),
            "{path} escapes the project"
        );
    }
    assert!(
        rig.call(methods::LIST_WORKSPACE_FILES, &chat, root, "linked")
            .await
            .is_err(),
        "a linked folder is not walked"
    );
    assert!(
        rig.call(methods::READ_WORKSPACE_FILE, &chat, root, ".git/config")
            .await
            .is_err(),
        "Git metadata stays unavailable"
    );

    // Every other file reads exactly as it does from a session in the same
    // project: the browser has no rules of its own for the workspace.
    rig.core
        .workspace
        .create_chat("session", Some("sp-granted"), None, None, None)
        .unwrap();
    let from_session = rig
        .call(methods::READ_WORKSPACE_FILE, "session", None, ".env")
        .await
        .map_err(|err| err.to_string());
    let from_workspace = rig
        .call(methods::READ_WORKSPACE_FILE, &chat, root, ".env")
        .await
        .map_err(|err| err.to_string());
    assert_eq!(from_workspace, from_session);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_workspaces_own_chat_may_name_a_project_root() {
    let rig = rig().await;
    let bot = rig.bot.id.clone();
    let marked = |marker: BotChat| move |chat: &mut Chat| chat.bot = Some(marker);
    rig.thread(
        "plan-thread",
        marked(BotChat::thread(
            &bot,
            BotOrigin::Owner,
            BotThread::Work {
                work_id: "w1".into(),
            },
        )),
    );
    rig.thread(
        "routine-thread",
        marked(BotChat::thread(
            &bot,
            BotOrigin::Routine,
            BotThread::Routine {
                routine_id: "r1".into(),
            },
        )),
    );
    rig.thread("peer-thread", marked(BotChat::new(&bot, BotOrigin::Peer)));
    // A row that claims to be the bot's own chat but is not the one it names.
    rig.thread("impostor", marked(BotChat::owner(&bot)));
    rig.thread("memory-pass", |chat| {
        chat.memory = Some(MemoryChat {
            store_id: "store".into(),
            scope: MemoryScope::Workspace {
                bot_id: bot.clone(),
            },
            pass_id: "pass".into(),
            topic: None,
        });
    });
    rig.core
        .workspace
        .create_chat("session", Some("sp-granted"), None, None, None)
        .unwrap();

    let hidden = [
        "plan-thread",
        "routine-thread",
        "peer-thread",
        "impostor",
        "memory-pass",
    ];
    for chat in hidden.iter().copied().chain(["session"]) {
        let err = rig
            .call(methods::LIST_WORKSPACE_FILES, chat, Some("sp-granted"), "")
            .await
            .expect_err(chat)
            .to_string();
        assert!(err.contains("workspace's own chat"), "{chat}: {err}");
        assert!(
            rig.client
                .call(
                    methods::SEARCH_FILES,
                    serde_json::json!({ "chatId": chat, "rootSpaceId": "sp-granted", "query": "a" }),
                )
                .await
                .is_err(),
            "{chat} searches no project root"
        );
    }
    for chat in hidden {
        assert!(
            rig.call(methods::LIST_WORKSPACE_FILES, chat, None, "")
                .await
                .is_err(),
            "{chat} still has no file browser"
        );
        assert_eq!(rig.roots(chat).await, [], "{chat} lists no roots");
    }

    // Another workspace's chat cannot reach this one's projects either.
    let other: Bot = serde_json::from_value(
        rig.client
            .call(
                methods::CREATE_BOT,
                serde_json::json!({ "targetDeviceId": rig.core.device_id, "name": "Other" }),
            )
            .await
            .expect("CreateBot"),
    )
    .unwrap();
    assert!(
        rig.call(
            methods::LIST_WORKSPACE_FILES,
            &other.chat_id,
            Some("sp-granted"),
            ""
        )
        .await
        .is_err(),
        "a project only another workspace grants"
    );
    assert_eq!(rig.roots(&other.chat_id).await.len(), 1);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_on_another_device_gets_no_project_root_here() {
    let rig = rig().await;
    // The workspace row says another device hosts it; this device only
    // holds a copy of its chat row.
    let mut bot = rig.core.workspace.bot(&rig.bot.id).unwrap().unwrap();
    bot.host_device_id = "other-device".into();
    let chat = rig.core.workspace.chat(&rig.bot.chat_id).unwrap().unwrap();
    rig.core.workspace.create_bot(&bot, &chat).unwrap();
    let err = rig
        .call(
            methods::LIST_WORKSPACE_FILES,
            &rig.bot.chat_id,
            Some("sp-granted"),
            "",
        )
        .await
        .expect_err("another device's workspace")
        .to_string();
    assert!(err.contains("workspace's own chat"), "{err}");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_diff_watch_follows_a_scope_edit() {
    let rig = rig().await;
    let secret = canonical(&rig.secret);
    let granted = canonical(&rig.granted);
    let mut diffs = rig.core.diff_sync.watch_diffs();
    // Settled: the first grant is watched and the rows have stopped moving.
    support::within("the first grant is watched", async {
        while !diffs.borrow_and_update().iter().any(|d| d.cwd == granted) {
            diffs.changed().await.expect("watch alive");
        }
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!diffs.borrow().iter().any(|d| d.cwd == secret));
    // A scope-only edit (no chat row changes with it), and no reconcile by
    // hand: the workspace edit itself brings the project in.
    rig.core
        .workspace
        .update_bot(
            &rig.bot.id,
            &cypher_doc::BotUpdate {
                scope: Some(BotScope {
                    projects: ProjectGrant::All,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let watched = support::within("a newly granted project is watched", async {
        loop {
            if let Some(diff) = diffs.borrow_and_update().iter().find(|d| d.cwd == secret) {
                break diff.clone();
            }
            diffs.changed().await.expect("watch alive");
        }
    })
    .await;
    assert!(watched.patch.contains("plans.txt"), "{}", watched.patch);
    assert_eq!(rig.roots(&rig.bot.chat_id).await.len(), 3);
    rig.core.shutdown().await;
}

impl Rig {
    async fn grant_read_root(
        &self,
        chat_id: &str,
        path: impl AsRef<Path>,
    ) -> Result<Vec<ChatFileRoot>, cypher_rpc::RpcError> {
        let value = self
            .client
            .call(
                methods::GRANT_CHAT_READ_ROOT,
                serde_json::json!({
                    "chatId": chat_id,
                    "path": path.as_ref().to_string_lossy(),
                }),
            )
            .await?;
        Ok(serde_json::from_value(value).expect("ChatFileRoot list"))
    }

    async fn call_with_grant(
        &self,
        method: &str,
        chat_id: &str,
        grant_id: &str,
        path: &str,
        extra: serde_json::Value,
    ) -> Result<serde_json::Value, cypher_rpc::RpcError> {
        let cwd = self
            .core
            .workspace
            .chat(chat_id)
            .unwrap()
            .and_then(|chat| chat.cwd)
            .unwrap_or_default();
        let mut params = serde_json::json!({
            "chatId": chat_id,
            "cwd": cwd,
            "path": path,
            "rootGrantId": grant_id,
        });
        if let Some(obj) = extra.as_object() {
            let map = params.as_object_mut().unwrap();
            for (k, v) in obj {
                map.insert(k.clone(), v.clone());
            }
        }
        self.client.call(method, params).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn grant_chat_read_root_works_for_sessions_and_workspaces_and_is_idempotent() {
    use base64::Engine as _;

    let rig = rig().await;
    let outside = rig._tmp.path().join("outside-shots");
    let nested = outside.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let img_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload";
    let shot_path = outside.join("preview.png");
    std::fs::write(&shot_path, img_bytes).unwrap();
    std::fs::write(outside.join("notes.txt"), "hello outside\n").unwrap();
    std::fs::write(nested.join("sub.txt"), "nested text\n").unwrap();

    // 1. Ordinary coding session: grant by file path -> grants parent directory.
    rig.core
        .workspace
        .create_chat("session", Some("sp-secret"), None, None, None)
        .unwrap();
    let roots = rig
        .grant_read_root("session", &shot_path)
        .await
        .expect("grant parent dir from file path");
    assert_eq!(roots.len(), 2, "{roots:?}");
    assert_eq!(roots[0].name, "secret");
    assert!(!roots[0].read_only);
    assert_eq!(roots[0].grant_id, None);
    let granted_root = &roots[1];
    assert_eq!(granted_root.space_id, None);
    assert_eq!(granted_root.checkout_id, None);
    assert!(granted_root.read_only);
    assert_eq!(granted_root.name, "outside-shots");
    assert_eq!(granted_root.path, canonical(&outside));
    let grant_id = granted_root.grant_id.clone().expect("grant_id");

    let without_checkout = |list: &[ChatFileRoot]| -> Vec<ChatFileRoot> {
        list.iter()
            .cloned()
            .map(|mut root| {
                root.checkout_id = None;
                root
            })
            .collect()
    };

    // Re-granting the same directory (either directly or via another file) is idempotent.
    let again_dir = rig.grant_read_root("session", &outside).await.unwrap();
    let again_file = rig
        .grant_read_root("session", outside.join("notes.txt"))
        .await
        .unwrap();
    assert_eq!(without_checkout(&again_dir), without_checkout(&roots));
    assert_eq!(without_checkout(&again_file), without_checkout(&roots));
    assert_eq!(
        without_checkout(&rig.roots("session").await),
        without_checkout(&roots)
    );

    // Granting a path already inside the session's default root does not add a duplicate grant.
    let same = rig
        .grant_read_root("session", rig.secret.join("plans.txt"))
        .await
        .unwrap();
    assert_eq!(without_checkout(&same), without_checkout(&roots));

    // Read text and binary chunks via rootGrantId.
    let text = rig
        .call_with_grant(
            methods::READ_WORKSPACE_FILE,
            "session",
            &grant_id,
            "notes.txt",
            serde_json::json!({}),
        )
        .await
        .expect("ReadWorkspaceFile via rootGrantId");
    assert_eq!(text["text"], "hello outside\n");

    let nested_text = rig
        .call_with_grant(
            methods::READ_WORKSPACE_FILE,
            "session",
            &grant_id,
            "nested/sub.txt",
            serde_json::json!({}),
        )
        .await
        .expect("nested ReadWorkspaceFile via rootGrantId");
    assert_eq!(nested_text["text"], "nested text\n");

    let chunk = rig
        .call_with_grant(
            methods::READ_WORKSPACE_FILE_CHUNK,
            "session",
            &grant_id,
            "preview.png",
            serde_json::json!({ "offset": 0 }),
        )
        .await
        .expect("ReadWorkspaceFileChunk via rootGrantId");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(chunk["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, img_bytes);
    assert_eq!(chunk["done"], true);

    // 2. Workspace chat: order is (1) default root, (2) granted projects, (3) read-only grants.
    let ws_roots = rig
        .grant_read_root(&rig.bot.chat_id, &outside)
        .await
        .expect("grant dir for workspace chat");
    assert_eq!(ws_roots.len(), 3, "{ws_roots:?}");
    assert_eq!(ws_roots[0].name, "Billing");
    assert!(!ws_roots[0].read_only);
    assert_eq!(ws_roots[1].space_id.as_deref(), Some("sp-granted"));
    assert!(!ws_roots[1].read_only);
    assert!(ws_roots[2].read_only);
    assert_eq!(ws_roots[2].space_id, None);
    assert_eq!(ws_roots[2].checkout_id, None);
    assert_eq!(ws_roots[2].path, canonical(&outside));
    let ws_grant_id = ws_roots[2].grant_id.clone().unwrap();
    assert_ne!(
        ws_grant_id, grant_id,
        "each chat receives its own distinct grant_id"
    );

    // Granting a path inside the workspace's own folder or granted project does not duplicate.
    assert_eq!(
        without_checkout(
            &rig.grant_read_root(&rig.bot.chat_id, rig.granted.join("a.txt"))
                .await
                .unwrap()
        ),
        without_checkout(&ws_roots)
    );
    assert_eq!(
        without_checkout(
            &rig.grant_read_root(&rig.bot.chat_id, Path::new(&rig.cwd).join("note.md"))
                .await
                .unwrap()
        ),
        without_checkout(&ws_roots)
    );

    let ws_read = rig
        .call_with_grant(
            methods::READ_WORKSPACE_FILE,
            &rig.bot.chat_id,
            &ws_grant_id,
            "notes.txt",
            serde_json::json!({}),
        )
        .await
        .expect("workspace chat reads granted outside dir");
    assert_eq!(ws_read["text"], "hello outside\n");

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn grant_chat_read_root_persists_across_reload_and_prunes_on_chat_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let repo = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("pic.txt"), "persisted\n").unwrap();
    support::init_repo(&repo, "init\n").await;

    let grant_a: String;
    let grant_b: String;
    {
        let core = support::assemble_mock(&data);
        let client = cypher_rpc::memory_client(core.rpc_service());
        core.workspace
            .create_space("sp-1", &core.device_id, repo.to_str().unwrap(), None, true)
            .unwrap();
        for id in ["chat-a", "chat-b"] {
            core.workspace
                .create_chat(id, Some("sp-1"), None, None, None)
                .unwrap();
        }
        let roots_a: Vec<ChatFileRoot> = serde_json::from_value(
            client
                .call(
                    methods::GRANT_CHAT_READ_ROOT,
                    serde_json::json!({ "chatId": "chat-a", "path": outside }),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let roots_b: Vec<ChatFileRoot> = serde_json::from_value(
            client
                .call(
                    methods::GRANT_CHAT_READ_ROOT,
                    serde_json::json!({ "chatId": "chat-b", "path": outside }),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        grant_a = roots_a[1].grant_id.clone().unwrap();
        grant_b = roots_b[1].grant_id.clone().unwrap();
        core.shutdown().await;
    }

    // Reload a fresh EngineCore on the same data directory.
    let core = support::assemble_mock(&data);
    let client = cypher_rpc::memory_client(core.rpc_service());
    let reloaded_a: Vec<ChatFileRoot> = serde_json::from_value(
        client
            .call(
                methods::LIST_CHAT_FILE_ROOTS,
                serde_json::json!({ "chatId": "chat-a" }),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reloaded_a.len(), 2);
    assert_eq!(reloaded_a[1].grant_id.as_deref(), Some(grant_a.as_str()));

    let cwd_a = core.workspace.chat("chat-a").unwrap().unwrap().cwd.unwrap();
    let read = client
        .call(
            methods::READ_WORKSPACE_FILE,
            serde_json::json!({
                "chatId": "chat-a",
                "cwd": cwd_a,
                "path": "pic.txt",
                "rootGrantId": grant_a,
            }),
        )
        .await
        .expect("grant survives engine restart");
    assert_eq!(read["text"], "persisted\n");

    // Delete chat-a via Mutate deleteChat: its grant is pruned, chat-b's stays.
    support::mutate(
        &core,
        serde_json::json!({ "op": "deleteChat", "chatId": "chat-a" }),
    )
    .await;
    let profile = cypher_engine::EngineProfile::development(
        &data,
        cypher_engine::DEFAULT_ORG_ID,
        cypher_engine::DEFAULT_USER_ID,
    );
    let store = cypher_sync::DocsStore::open(profile.store_root()).unwrap();
    assert!(
        store.list_chat_read_roots("chat-a").unwrap().is_empty(),
        "deleted chat's read-root grants are pruned"
    );
    assert_eq!(
        store.list_chat_read_roots("chat-b").unwrap().len(),
        1,
        "other chat's read-root grants stay"
    );
    let reloaded_b: Vec<ChatFileRoot> = serde_json::from_value(
        client
            .call(
                methods::LIST_CHAT_FILE_ROOTS,
                serde_json::json!({ "chatId": "chat-b" }),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reloaded_b[1].grant_id.as_deref(), Some(grant_b.as_str()));

    // Direct workspace deletion (and tombstoned rows) also prune grants.
    core.workspace.delete_chat("chat-b").unwrap();
    assert!(
        store.list_chat_read_roots("chat-b").unwrap().is_empty(),
        "workspace.delete_chat prunes read-root grants"
    );

    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn grant_chat_read_root_enforces_security_boundaries_and_read_only_mode() {
    let rig = rig().await;
    rig.core
        .workspace
        .create_chat("chat-a", Some("sp-secret"), None, None, None)
        .unwrap();
    rig.core
        .workspace
        .create_chat("chat-b", Some("sp-secret"), None, None, None)
        .unwrap();

    // 1. Overly broad / system / home / invalid roots are strictly rejected.
    let mut blocked = vec![
        "/".to_string(),
        "/file.png".to_string(),
        "~".to_string(),
        "~/file.png".to_string(),
        "/etc".to_string(),
        "/etc/hosts".to_string(),
        "relative/path.png".to_string(),
        "".to_string(),
        rig._tmp
            .path()
            .join("does-not-exist/deep/file.png")
            .to_string_lossy()
            .into_owned(),
    ];
    for candidate in [
        "/private/etc",
        "/System",
        "/var/db",
        "/private/var/db",
        "/Library/Keychains",
    ] {
        if Path::new(candidate).exists() {
            blocked.push(candidate.to_string());
        }
    }
    for path in &blocked {
        let err = rig
            .grant_read_root("chat-a", path)
            .await
            .expect_err(&format!("expected rejection for {path}"));
        assert!(!err.to_string().is_empty(), "{path}");
    }

    // Unknown chat is rejected.
    assert!(
        rig.grant_read_root("no-such-chat", rig._tmp.path())
            .await
            .is_err()
    );

    // 2. Grant an outside folder containing normal files, sensitive files, and escape symlinks.
    let outside = rig._tmp.path().join("outside-sec");
    let escape_target = rig._tmp.path().join("ungranted-other");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&escape_target).unwrap();
    std::fs::write(outside.join("ok.txt"), "safe content\n").unwrap();
    std::fs::write(outside.join(".env.example"), "EXAMPLE=1\n").unwrap();
    std::fs::write(outside.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(outside.join(".env.local"), "SECRET=2\n").unwrap();
    std::fs::write(outside.join("prod.env"), "SECRET=3\n").unwrap();
    std::fs::write(outside.join("private.key"), "KEYDATA\n").unwrap();
    std::fs::write(outside.join("cert.pem"), "PEMDATA\n").unwrap();
    std::fs::write(outside.join("id_rsa"), "SSHKEY\n").unwrap();
    std::fs::write(outside.join("service-account-prod.json"), "{}\n").unwrap();
    std::fs::write(escape_target.join("leak.txt"), "leaked\n").unwrap();
    std::os::unix::fs::symlink(
        escape_target.join("leak.txt"),
        outside.join("escape-file.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&escape_target, outside.join("escape-dir")).unwrap();
    std::os::unix::fs::symlink(outside.join(".env"), outside.join("env-alias.txt")).unwrap();

    let roots = rig.grant_read_root("chat-a", &outside).await.unwrap();
    let grant_id = roots[1].grant_id.clone().unwrap();

    // Safe files (and explicit .env.example template exception) read cleanly.
    assert_eq!(
        rig.call_with_grant(
            methods::READ_WORKSPACE_FILE,
            "chat-a",
            &grant_id,
            "ok.txt",
            serde_json::json!({}),
        )
        .await
        .unwrap()["text"],
        "safe content\n"
    );
    assert_eq!(
        rig.call_with_grant(
            methods::READ_WORKSPACE_FILE,
            "chat-a",
            &grant_id,
            ".env.example",
            serde_json::json!({}),
        )
        .await
        .unwrap()["text"],
        "EXAMPLE=1\n"
    );

    // 3. Sensitive files inside the granted folder are refused on BOTH text and chunk reads.
    for sensitive in [
        ".env",
        ".env.local",
        "prod.env",
        "private.key",
        "cert.pem",
        "id_rsa",
        "service-account-prod.json",
    ] {
        for (method, extra) in [
            (methods::READ_WORKSPACE_FILE, serde_json::json!({})),
            (
                methods::READ_WORKSPACE_FILE_CHUNK,
                serde_json::json!({ "offset": 0 }),
            ),
        ] {
            let err = rig
                .call_with_grant(method, "chat-a", &grant_id, sensitive, extra)
                .await
                .expect_err(&format!("{method} must reject sensitive {sensitive}"));
            assert!(
                err.to_string().contains("Sensitive"),
                "{method} {sensitive}: {err}"
            );
        }
    }

    // 4. Symlink escapes and path traversal out of the granted folder are refused.
    for escape in [
        "escape-file.txt",
        "escape-dir/leak.txt",
        "env-alias.txt",
        "../ungranted-other/leak.txt",
        "/etc/hosts",
    ] {
        assert!(
            rig.call_with_grant(
                methods::READ_WORKSPACE_FILE,
                "chat-a",
                &grant_id,
                escape,
                serde_json::json!({}),
            )
            .await
            .is_err(),
            "escape must be refused: {escape}"
        );
        assert!(
            rig.call_with_grant(
                methods::READ_WORKSPACE_FILE_CHUNK,
                "chat-a",
                &grant_id,
                escape,
                serde_json::json!({ "offset": 0 }),
            )
            .await
            .is_err(),
            "chunk escape must be refused: {escape}"
        );
    }

    // 5. All mutating and non-read RPCs explicitly reject rootGrantId.
    for (method, path, extra) in [
        (methods::LIST_WORKSPACE_FILES, "", serde_json::json!({})),
        (
            methods::WRITE_WORKSPACE_FILE,
            "ok.txt",
            serde_json::json!({ "text": "tampered" }),
        ),
        (
            methods::WRITE_WORKSPACE_FILE_CHUNK,
            "new.txt",
            serde_json::json!({ "offset": 0, "data": "aGk=" }),
        ),
        (
            methods::CREATE_WORKSPACE_ENTRY,
            "created.txt",
            serde_json::json!({ "directory": false }),
        ),
        (
            methods::MOVE_WORKSPACE_ENTRY,
            "ok.txt",
            serde_json::json!({ "to": "moved.txt" }),
        ),
        (
            methods::COPY_WORKSPACE_ENTRY,
            "ok.txt",
            serde_json::json!({ "to": "copied.txt" }),
        ),
        (
            methods::DELETE_WORKSPACE_ENTRY,
            "ok.txt",
            serde_json::json!({ "permanent": true }),
        ),
    ] {
        let err = rig
            .call_with_grant(method, "chat-a", &grant_id, path, extra)
            .await
            .expect_err(&format!("{method} must reject rootGrantId"));
        assert!(err.to_string().contains("Read-only"), "{method}: {err}");
    }
    assert_eq!(
        std::fs::read_to_string(outside.join("ok.txt")).unwrap(),
        "safe content\n",
        "file on disk untouched"
    );
    assert!(!outside.join("new.txt").exists());
    assert!(!outside.join("created.txt").exists());

    // SearchFiles and ResolveGitRef also reject rootGrantId.
    assert!(
        rig.client
            .call(
                methods::SEARCH_FILES,
                serde_json::json!({
                    "chatId": "chat-a",
                    "rootGrantId": grant_id,
                    "query": "ok",
                }),
            )
            .await
            .is_err()
    );
    assert!(
        rig.client
            .call(
                methods::RESOLVE_GIT_REF,
                serde_json::json!({
                    "chatId": "chat-a",
                    "rootGrantId": grant_id,
                    "ref": { "kind": "commit", "sha": "deadbeef" },
                }),
            )
            .await
            .is_err()
    );

    // 6. Specifying both rootSpaceId and rootGrantId is rejected.
    let both_err = rig
        .call_with_grant(
            methods::READ_WORKSPACE_FILE,
            &rig.bot.chat_id,
            &grant_id,
            "a.txt",
            serde_json::json!({ "rootSpaceId": "sp-granted" }),
        )
        .await
        .expect_err("rootSpaceId and rootGrantId are mutually exclusive");
    assert!(both_err.to_string().contains("at most one"), "{both_err}");

    // 7. Cross-chat reuse of another chat's grant_id MUST be refused!
    for other_chat in ["chat-b", rig.bot.chat_id.as_str()] {
        for (method, extra) in [
            (methods::READ_WORKSPACE_FILE, serde_json::json!({})),
            (
                methods::READ_WORKSPACE_FILE_CHUNK,
                serde_json::json!({ "offset": 0 }),
            ),
        ] {
            let err = rig
                .call_with_grant(method, other_chat, &grant_id, "ok.txt", extra)
                .await
                .expect_err(&format!("{other_chat} must not reuse chat-a's grant_id"));
            assert!(
                err.to_string().contains("not been granted"),
                "{other_chat} {method}: {err}"
            );
        }
    }

    // 8. Agents on the agent socket cannot self-grant outside folders.
    let agent_client = cypher_rpc::memory_client(rig.core.agent_rpc_service());
    assert!(
        agent_client
            .call(
                methods::GRANT_CHAT_READ_ROOT,
                serde_json::json!({ "chatId": "chat-a", "path": outside }),
            )
            .await
            .is_err(),
        "AgentRpc must not expose GrantChatReadRoot"
    );

    rig.core.shutdown().await;
}
