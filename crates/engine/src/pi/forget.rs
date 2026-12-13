//! A deleted chat's permission traces go on its host (owner, 12 Dec,
//! permission-card-3b/3c): its per-chat permission files (the provenance
//! ledger, taint, denials, level) and its Quick-chat "Always in this chat"
//! rules ([`crate::pi::permissions::forget_chat`]).
//!
//! **Why here.** No RPC reaches the host for every deletion: `Mutate
//! deleteChat` runs on whichever engine the client talks to (a desktop
//! deleting a chat hosted on another device runs it on its own engine; it is
//! not forwardable), and `DeleteScratchDir` is sent only for Quick chats.
//! What every deletion does reach the host with is the chat row's tombstone
//! in the registry: the desktop's own `Mutate`, the phone's `Mutate` over the
//! relay, another desktop's delete synced through the Edge, a project's
//! delete (`deleteSpace`), a parent's cascade to its subagent chats, and the
//! engine's own deletes of workspace threads, plan, routine and memory
//! sessions all tombstone it. So the host watches its chat list, and on
//! start and after every change of it (a burst settles first) sweeps: every
//! chat that has traces here ([`permissions::chats_with_traces`]), is not in
//! the live list **and** whose row is tombstoned is deleted, and what it
//! left in the permission system on this device goes. A chat missing from
//! the list for any other reason (a replaced registry after a sign-out, a
//! row it can't read, one not synced yet) has no tombstone and keeps
//! everything.
//!
//! A sweep, not a diff of the list: the list is a watch, which keeps only
//! its latest value, so a chat created and deleted between two looks (a
//! short side chat, a burst while a sweep runs, the engine's start) never
//! "leaves" it — and when both happen before the list is published at all,
//! the list does not even change. So a sweep also runs every
//! [`SWEEP_EVERY`]. The sweep also cleans after chats deleted while the
//! engine was not running, or by an engine from before this watch.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::host::workspace_host::WorkspaceHost;
use crate::pi::permissions;
use crate::pi::runtime::PiRuntimePaths;

/// How long a burst of chat-list changes settles before a sweep.
const SETTLE: Duration = Duration::from_millis(500);
/// A sweep without a change of the list: for a chat whose whole life fell
/// between two publishes of it.
const SWEEP_EVERY: Duration = Duration::from_secs(600);

/// Start the watch (on the current Tokio runtime). The handle is the
/// engine's to abort at shutdown.
pub(crate) fn spawn(
    workspace: WorkspaceHost,
    paths: PiRuntimePaths,
) -> Option<tokio::task::JoinHandle<()>> {
    let handle = tokio::runtime::Handle::try_current().ok()?;
    Some(handle.spawn(watch(workspace, paths, SWEEP_EVERY)))
}

async fn watch(workspace: WorkspaceHost, paths: PiRuntimePaths, every: Duration) {
    let mut chats = workspace.watch_chats();
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let live: BTreeSet<String> = chats
            .borrow_and_update()
            .iter()
            .map(|chat| chat.id.clone())
            .collect();
        let traced = {
            let paths = paths.clone();
            crate::util::off_runtime(move || permissions::chats_with_traces(&paths))
                .await
                .unwrap_or_default()
        };
        let gone = deleted(
            &workspace,
            traced.into_iter().filter(|id| !live.contains(id)),
        );
        forget(&paths, gone).await;
        tokio::select! {
            changed = chats.changed() => {
                if changed.is_err() {
                    return;
                }
                tokio::time::sleep(SETTLE).await;
            }
            _ = tick.tick() => {}
        }
    }
}

/// The chats of `ids` whose rows are tombstoned (looked up after the live
/// list was read: a chat deleted in between is caught now or by the next
/// sweep, a chat created in between has no tombstone).
fn deleted(workspace: &WorkspaceHost, ids: impl Iterator<Item = String>) -> Vec<String> {
    ids.filter(|id| workspace.chat_is_tombstoned(id)).collect()
}

async fn forget(paths: &PiRuntimePaths, chat_ids: Vec<String>) {
    if chat_ids.is_empty() {
        return;
    }
    let paths = paths.clone();
    let done = crate::util::off_runtime(move || {
        chat_ids
            .into_iter()
            .map(|id| {
                let result = permissions::forget_chat(&paths, &id);
                (id, result)
            })
            .collect::<Vec<_>>()
    })
    .await;
    let Ok(done) = done else {
        return;
    };
    for (chat, result) in done {
        match result {
            Ok(permissions::Forgotten { rules: 0, files: 0 }) => {}
            Ok(gone) => tracing::info!(
                chat = %chat,
                rules = gone.rules,
                files = gone.files,
                "deleted chat's permission rules and files removed"
            ),
            Err(err) => tracing::warn!(chat = %chat, error = %err,
                "deleted chat's permission files not all removed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use cypher_doc::RegistryRow;
    use cypher_sync::DocsStore;

    use super::*;
    use crate::host::workspace_host::WorkspaceHostConfig;

    fn paths(dir: &Path) -> PiRuntimePaths {
        PiRuntimePaths {
            root: dir.join("pi-runtime"),
            current: dir.join("pi-runtime/current"),
            executable: dir.join("pi-runtime/current/bin/pi"),
            npm_executable: dir.join("pi-runtime/current/bin/npm"),
            package_dir: dir.join("pi-runtime/current/pi"),
            agent_dir: dir.join("pi-runtime/agent"),
        }
    }

    fn host(dir: &Path) -> WorkspaceHost {
        WorkspaceHost::open(
            Arc::new(DocsStore::open(dir).unwrap()),
            WorkspaceHostConfig {
                device_id: "dev-a".into(),
                device_name: "Host".into(),
                platform: "macos".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap()
    }

    fn files_of(paths: &PiRuntimePaths, chat: &str) -> Vec<bool> {
        permissions::chat_files(paths, chat)
            .iter()
            .map(|path| path.exists())
            .collect()
    }

    fn rule_projects(paths: &PiRuntimePaths) -> Vec<String> {
        let root: serde_json::Value =
            serde_json::from_slice(&std::fs::read(permissions::settings_path(paths)).unwrap())
                .unwrap();
        ["rules", "commands"]
            .iter()
            .flat_map(|key| root[*key].as_array().cloned().unwrap_or_default())
            .map(|entry| entry["project"].as_str().unwrap_or("-").to_string())
            .collect()
    }

    /// Waits for the watch (its own task) to have acted, up to 10 s.
    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "timed out waiting for: {what}");
    }

    /// Owner, 12 Dec (permission-card-3c): every chat's provenance log goes
    /// when the chat is deleted — here, from this device and from another
    /// one (its tombstone applied as the registry room applies server rows)
    /// — and a Quick chat's "Always in this chat" rules with it; other
    /// chats' files and every other lasting rule stay.
    #[tokio::test]
    async fn the_host_forgets_a_deleted_chats_permission_traces_wherever_it_was_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let workspace = host(&dir.path().join("docs"));
        let scratch = |id: &str| format!("/private/var/folders/x/T/cypher-scratch/{id}");

        // A project chat, a Quick chat, a chat that stays, and one deleted
        // before the watch ran.
        for (id, cwd) in [
            ("chat-project", "/Users/me/src/app".to_string()),
            ("chat-quick", scratch("chat-quick")),
            ("chat-keep", "/Users/me/src/app".to_string()),
            ("chat-early", "/Users/me/src/app".to_string()),
        ] {
            workspace
                .create_chat(id, None, Some("dev-a"), None, Some(cwd))
                .unwrap();
            for path in permissions::chat_files(&paths, id) {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "{}\n").unwrap();
            }
        }
        std::fs::write(
            permissions::settings_path(&paths),
            serde_json::json!({
                "enabled": true,
                "rules": [
                    { "capability": "write", "path": "/tmp/a", "createdAt": "t", "project": "/Users/me/src/app" },
                    { "capability": "write", "path": "/tmp/q", "createdAt": "t", "project": scratch("chat-quick") },
                    { "capability": "write", "path": "/tmp/k", "createdAt": "t", "project": scratch("chat-keep") }
                ],
                "commands": [
                    { "match": ["npm", "install"], "decision": "allow", "project": scratch("chat-quick") },
                    { "match": ["make"], "decision": "allow", "project": "/Users/me/src/app" }
                ]
            })
            .to_string(),
        )
        .unwrap();
        workspace.delete_chat("chat-early").unwrap();
        assert!(workspace.chat_is_tombstoned("chat-early"));
        // Files of a chat this registry has no row of (not synced yet, or
        // another account's): no tombstone, kept.
        for path in permissions::chat_files(&paths, "chat-unknown") {
            std::fs::write(path, "{}\n").unwrap();
        }

        let task = spawn(workspace.clone(), paths.clone()).expect("a runtime");

        // Deleted before the watch: cleaned when it starts.
        until("the earlier deletion's files", || {
            files_of(&paths, "chat-early") == [false; 4]
        })
        .await;

        // Deleted here (`Mutate deleteChat` tombstones the row the same way).
        workspace.delete_chat("chat-project").unwrap();
        until("the project chat's files", || {
            files_of(&paths, "chat-project") == [false; 4]
        })
        .await;
        assert_eq!(files_of(&paths, "chat-quick"), [true; 4]);
        assert_eq!(files_of(&paths, "chat-keep"), [true; 4]);
        assert_eq!(
            rule_projects(&paths),
            [
                "/Users/me/src/app".to_string(),
                scratch("chat-quick"),
                scratch("chat-keep"),
                scratch("chat-quick"),
                "/Users/me/src/app".to_string(),
            ],
            "a project chat's delete takes no lasting rule"
        );

        // Deleted on another device: only its tombstone reaches this host.
        workspace.batch(|doc| {
            doc.apply_rows(
                1,
                vec![RegistryRow {
                    kind: "chats".into(),
                    id: "chat-quick".into(),
                    seq: 1,
                    deleted: true,
                    del_hlc: Some("9999999999999-000000-dev-b".into()),
                    fields: Default::default(),
                    clocks: Default::default(),
                }],
            )
        });
        until("the Quick chat's files", || {
            files_of(&paths, "chat-quick") == [false; 4]
        })
        .await;
        until("the Quick chat's rules", || {
            !rule_projects(&paths).contains(&scratch("chat-quick"))
        })
        .await;
        assert_eq!(
            rule_projects(&paths),
            [
                "/Users/me/src/app".to_string(),
                scratch("chat-keep"),
                "/Users/me/src/app".to_string(),
            ]
        );
        assert_eq!(
            files_of(&paths, "chat-keep"),
            [true; 4],
            "the other chat's stay"
        );

        // Created and deleted between two looks at the list (the watch keeps
        // only the latest value): still found, by its files and tombstone.
        workspace
            .create_chat("chat-blink", None, Some("dev-a"), None, None)
            .unwrap();
        for path in permissions::chat_files(&paths, "chat-blink") {
            std::fs::write(path, "{}\n").unwrap();
        }
        workspace.delete_chat("chat-blink").unwrap();
        // Its whole life fell between two publishes: the list didn't change.
        // The next change of it (any chat's) sweeps.
        workspace.rename_chat("chat-keep", "Kept").unwrap();
        until("the blinking chat's files", || {
            files_of(&paths, "chat-blink") == [false; 4]
        })
        .await;
        assert_eq!(
            files_of(&paths, "chat-unknown"),
            [true; 4],
            "no tombstone, kept"
        );
        assert_eq!(files_of(&paths, "chat-keep"), [true; 4]);
        assert_eq!(
            workspace
                .read_chats()
                .unwrap()
                .iter()
                .map(|chat| chat.id.as_str())
                .collect::<Vec<_>>(),
            ["chat-keep"]
        );
        task.abort();
    }

    /// A chat whose whole life fell between two publishes of the list (so
    /// the list never changes) is found by the timed sweep.
    #[tokio::test]
    async fn the_timed_sweep_finds_a_chat_the_list_never_showed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let workspace = host(&dir.path().join("docs"));
        workspace
            .create_chat("chat-keep", None, Some("dev-a"), None, None)
            .unwrap();
        for id in ["chat-keep", "chat-blink"] {
            for path in permissions::chat_files(&paths, id) {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "{}\n").unwrap();
            }
        }
        let task = tokio::spawn(watch(
            workspace.clone(),
            paths.clone(),
            Duration::from_millis(200),
        ));
        // Let the first sweep and the first publish pass.
        let mut chats = workspace.watch_chats();
        until("the first publish", || {
            chats
                .borrow_and_update()
                .iter()
                .any(|c| c.id == "chat-keep")
        })
        .await;
        workspace
            .create_chat("chat-blink", None, Some("dev-a"), None, None)
            .unwrap();
        workspace.delete_chat("chat-blink").unwrap();
        until("the timed sweep", || {
            files_of(&paths, "chat-blink") == [false; 4]
        })
        .await;
        assert_eq!(files_of(&paths, "chat-keep"), [true; 4]);
        task.abort();
    }
}
