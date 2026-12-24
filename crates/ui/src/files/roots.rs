//! A workspace chat's file roots: the folders its Files and Git surfaces
//! may open (`ListChatFileRoots`, docs/features/files.md "Workspace
//! chats"). The workspace's own folder comes first (the chat's cwd), then
//! each project its scope grants on the workspace's host, sorted by name.
//!
//! A session has one root, its checkout, and keeps the single-root code
//! paths; everything here is for a workspace's own chat. Pure: the state
//! holds the list ([`crate::state::AppState::file_roots`]), the surfaces
//! read it through these rules.

use cypher_proto::{Bot, Chat, ChatFileRoot};

use super::links;

/// Which root: a granted project's space id, `None` for the workspace's
/// own folder (the default root).
pub type RootId = Option<String>;

/// Whether `chat` is a workspace's own chat: the owner's Main thread that
/// its workspace names as its chat. Hidden threads (plans, routines, peer
/// answers), memory passes and a marker whose workspace is gone are not.
#[cfg(test)]
pub fn is_workspace_chat(chat: &Chat, bots: &[Bot]) -> bool {
    is_open_workspace_chat(chat, bots, &[])
}

/// Whether `chat` is any open owner topic of a live workspace: either the
/// workspace's primary `Bot.chat_id` or a whole-doc `Open` `BotSegment`.
pub fn is_open_workspace_chat(
    chat: &Chat,
    bots: &[Bot],
    segments: &[cypher_proto::BotSegment],
) -> bool {
    let Some(marker) = chat.bot.as_ref().filter(|marker| marker.is_owner_chat()) else {
        return false;
    };
    !chat.is_memory_pass()
        && bots.iter().any(|bot| {
            bot.id == marker.bot_id
                && (bot.chat_id == chat.id
                    || segments.iter().any(|seg| {
                        seg.bot_id == bot.id
                            && seg.chat_id == chat.id
                            && seg.state == cypher_proto::SegmentState::Open
                            && !seg.is_range()
                    }))
        })
}

/// The list an older engine (no `ListChatFileRoots`) stands for: the
/// workspace's own folder only. Empty when the chat has no folder.
pub fn fallback_roots(chat: &Chat, name: &str) -> Vec<ChatFileRoot> {
    chat.cwd
        .iter()
        .map(|cwd| ChatFileRoot {
            space_id: None,
            grant_id: None,
            read_only: false,
            name: name.to_owned(),
            path: cwd.clone(),
            checkout_id: None,
        })
        .collect()
}

/// The root a surface shows: the picked one while it is still listed (and
/// `eligible`), else the first granted project, else the first root.
/// `eligible` narrows the choice (Git: checkouts only). Session-scoped
/// `read_only` grants are never eligible for writable Files/Git pickers.
pub fn pick<'a>(
    roots: &'a [ChatFileRoot],
    picked: Option<&RootId>,
    eligible: impl Fn(&ChatFileRoot) -> bool,
) -> Option<&'a ChatFileRoot> {
    let eligible = |root: &ChatFileRoot| !root.read_only && eligible(root);
    if let Some(picked) = picked
        && let Some(root) = roots
            .iter()
            .find(|root| root.space_id == *picked && eligible(root))
    {
        return Some(root);
    }
    roots
        .iter()
        .find(|root| root.space_id.is_some() && eligible(root))
        .or_else(|| roots.iter().find(|root| eligible(root)))
}

/// macOS symlink alias between `/private/tmp` ↔ `/tmp` and
/// `/private/var` ↔ `/var` (and paths underneath them).
///
/// The engine canonicalizes roots (`/tmp` → `/private/tmp`), while chat replies
/// usually name `/tmp/…` or `/var/…`. Matching both spellings lets links,
/// images and file previews map back to the host's canonical `ChatFileRoot`.
pub fn macos_path_alias(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    for (canonical, alias) in [("/private/tmp", "/tmp"), ("/private/var", "/var")] {
        if trimmed == canonical {
            return Some(alias.to_owned());
        }
        if let Some(rest) = trimmed
            .strip_prefix(canonical)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return Some(format!("{alias}/{rest}"));
        }
        if trimmed == alias {
            return Some(canonical.to_owned());
        }
        if let Some(rest) = trimmed
            .strip_prefix(alias)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return Some(format!("{canonical}/{rest}"));
        }
    }
    None
}

/// Canonical length for nesting precedence so `/tmp/sub` and `/private/tmp/sub`
/// compare identically against `/private/tmp` and `/tmp`.
fn nesting_len(path: &str) -> usize {
    let trimmed = path.trim_end_matches('/');
    if trimmed == "/tmp"
        || trimmed.starts_with("/tmp/")
        || trimmed == "/var"
        || trimmed.starts_with("/var/")
    {
        trimmed.len() + "/private".len()
    } else {
        trimmed.len()
    }
}

/// Resolve `path` inside `root_path`, also matching macOS `/private/tmp` ↔
/// `/tmp` and `/private/var` ↔ `/var` aliases for absolute paths.
pub fn resolve_in_root(path: &str, root_path: &str) -> Result<String, String> {
    match links::resolve(path, root_path) {
        Ok(relative) => Ok(relative),
        Err(outside) => {
            if path.starts_with('/')
                && let Some(alias) = macos_path_alias(root_path)
                && let Ok(relative) = links::resolve(path, &alias)
            {
                return Ok(relative);
            }
            Err(outside)
        }
    }
}

/// Infer a remote host's home directory when `cwd` starts with `~/` (or equals
/// `~`) and `canonical_root` is the canonical default root returned by
/// `ListChatFileRoots` (matching iOS `WorkspaceBrowserSession.imageContext`).
pub fn infer_home(cwd: &str, canonical_root: &str) -> Option<String> {
    let cwd = cwd.trim_end_matches('/');
    let root = canonical_root.trim_end_matches('/');
    if !root.starts_with('/') {
        return None;
    }
    if cwd == "~" {
        return Some(root.to_owned());
    }
    let rest = cwd.strip_prefix("~/")?;
    let suffix = format!("/{rest}");
    let home = root.strip_suffix(&suffix)?;
    (home.starts_with('/') && home.len() > 1).then(|| home.to_owned())
}

/// The root an absolute `path` lies in (the innermost one when roots
/// nest), with the path relative to it (`""` for the root itself). `None`
/// outside every root.
pub fn containing<'a>(roots: &'a [ChatFileRoot], path: &str) -> Option<(&'a ChatFileRoot, String)> {
    roots
        .iter()
        .filter_map(|root| {
            resolve_in_root(path, &root.path)
                .ok()
                .map(|relative| (root, relative))
        })
        .max_by_key(|(root, _)| nesting_len(&root.path))
}

/// Where a chat link's path may be, in the order to try: an absolute path
/// only in the root it lies in (writable or read-only grant); a relative one
/// in the chat's own folder first, then each granted project, in list order
/// (skipping `read_only` grants and any `../` that climbs out of a root).
/// Indices into `roots`, with the path relative to that root.
pub fn candidates(roots: &[ChatFileRoot], path: &str) -> Vec<(usize, String)> {
    if path.starts_with('/') {
        return containing(roots, path)
            .and_then(|(root, relative)| {
                roots
                    .iter()
                    .position(|r| std::ptr::eq(r, root))
                    .map(|ix| (ix, relative))
            })
            .into_iter()
            .collect();
    }
    roots
        .iter()
        .enumerate()
        .filter(|(_, root)| !root.read_only)
        .filter_map(|(ix, root)| {
            links::resolve(path, &root.path)
                .ok()
                .map(|relative| (ix, relative))
        })
        .collect()
}

/// `relative` inside `root` as one absolute path: how a workspace chat's
/// resolved reference travels to the link handler, which finds the root
/// again with [`containing`].
pub fn join(root: &ChatFileRoot, relative: &str) -> String {
    let base = root.path.trim_end_matches('/');
    if relative.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{relative}")
    }
}

/// How a path inside a root reads to the owner: the root's name, then the
/// path in it (`cypher/src/a.rs`). The name alone for the root itself.
pub fn display(root: &ChatFileRoot, relative: &str) -> String {
    if relative.is_empty() {
        root.name.clone()
    } else {
        format!("{}/{relative}", root.name)
    }
}

/// What `ListChatFileRoots` was asked for: the chat, its host, and what
/// decides its base roots (for a workspace's own chat: its scope and host
/// projects; for an ordinary coding session: its cwd and project). `None`
/// for memory passes or chats without a folder.
#[cfg(test)]
pub fn list_key(chat: &Chat, bots: &[Bot], spaces: &[cypher_proto::Space]) -> Option<String> {
    list_key_with_segments(chat, bots, &[], spaces)
}

/// [`list_key`] recognizing parallel open workspace topics in `segments`.
pub fn list_key_with_segments(
    chat: &Chat,
    bots: &[Bot],
    segments: &[cypher_proto::BotSegment],
    spaces: &[cypher_proto::Space],
) -> Option<String> {
    if is_open_workspace_chat(chat, bots, segments) {
        let bot_id = chat.bot.as_ref().map(|m| m.bot_id.as_str());
        let bot = bots
            .iter()
            .find(|bot| Some(bot.id.as_str()) == bot_id || bot.chat_id == chat.id)?;
        let mut granted: Vec<String> = spaces
            .iter()
            .filter(|space| {
                space.device_id == bot.host_device_id && bot.scope.sees_space(&space.id)
            })
            .map(|space| {
                format!(
                    "{}={}@{}#{}",
                    space.id,
                    space.display_name(),
                    space.path,
                    space.checkout_id.as_deref().unwrap_or_default()
                )
            })
            .collect();
        granted.sort();
        return Some(format!(
            "workspace|{}|{}|{}|{}|{}",
            chat.id,
            chat.device_id,
            chat.cwd.as_deref().unwrap_or_default(),
            bot.name,
            granted.join(",")
        ));
    }
    if chat.is_memory_pass() {
        return None;
    }
    let cwd = chat.cwd.as_deref()?;
    let space = chat
        .space_id
        .as_deref()
        .and_then(|id| spaces.iter().find(|s| s.id == id));
    Some(format!(
        "session|{}|{}|{}|{}|{}|{}",
        chat.id,
        chat.device_id,
        cwd,
        chat.space_id.as_deref().unwrap_or_default(),
        chat.checkout_id.as_deref().unwrap_or_default(),
        space.map(|s| s.path.as_str()).unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures;
    use cypher_proto::BotChat;

    fn root(space: Option<&str>, name: &str, path: &str) -> ChatFileRoot {
        ChatFileRoot {
            space_id: space.map(str::to_owned),
            grant_id: None,
            read_only: false,
            name: name.into(),
            path: path.into(),
            checkout_id: space.map(|id| format!("co-{id}")),
        }
    }

    fn roots() -> Vec<ChatFileRoot> {
        vec![
            root(None, "Billing", "/data/bots/b"),
            root(Some("api"), "api", "/src/api"),
            root(Some("web"), "web", "/src/web"),
        ]
    }

    #[test]
    fn only_a_workspaces_own_chat_has_roots() {
        let bots = vec![test_fixtures::bot()];
        let own = Chat {
            id: "bot-chat".into(),
            bot: Some(BotChat::owner("b")),
            ..test_fixtures::chat()
        };
        assert!(is_workspace_chat(&own, &bots));
        // A hidden thread of the same workspace.
        let thread = Chat {
            bot: Some(BotChat::thread(
                "b",
                cypher_proto::BotOrigin::Owner,
                cypher_proto::BotThread::Work {
                    work_id: "w".into(),
                },
            )),
            ..own.clone()
        };
        assert!(!is_workspace_chat(&thread, &bots));
        // A routine's thread is not the owner's.
        let routine = Chat {
            bot: Some(BotChat::new("b", cypher_proto::BotOrigin::Routine)),
            ..own.clone()
        };
        assert!(!is_workspace_chat(&routine, &bots));
        // A marker naming a chat the workspace does not call its own.
        let other = Chat {
            id: "elsewhere".into(),
            ..own.clone()
        };
        assert!(!is_workspace_chat(&other, &bots));
        // The workspace is gone.
        assert!(!is_workspace_chat(&own, &[]));
        // A plain session.
        assert!(!is_workspace_chat(&test_fixtures::chat(), &bots));
    }

    #[test]
    fn the_shown_root_is_the_pick_else_the_first_project() {
        let roots = roots();
        let any = |_: &ChatFileRoot| true;
        // Nothing picked: the first granted project, not the workspace's
        // own folder.
        assert_eq!(pick(&roots, None, any).unwrap().name, "api");
        // A pick (the picker, or the last opened reference) wins.
        let web = Some("web".to_string());
        assert_eq!(pick(&roots, Some(&web), any).unwrap().name, "web");
        assert_eq!(pick(&roots, Some(&None), any).unwrap().name, "Billing");
        // A pick no longer listed (the grant was withdrawn) falls back.
        let gone = Some("gone".to_string());
        assert_eq!(pick(&roots, Some(&gone), any).unwrap().name, "api");
        // No granted project: the workspace's folder.
        assert_eq!(pick(&roots[..1], None, any).unwrap().name, "Billing");
        assert!(pick(&[], None, any).is_none());
    }

    #[test]
    fn git_picks_only_checkouts() {
        let mut roots = roots();
        roots[1].checkout_id = None;
        let git = |root: &ChatFileRoot| root.checkout_id.is_some();
        // "api" is not a checkout: the first one that is.
        assert_eq!(pick(&roots, None, git).unwrap().name, "web");
        // Picking the workspace's folder in Files leaves Git on a checkout.
        assert_eq!(pick(&roots, Some(&None), git).unwrap().name, "web");
        assert!(pick(&roots[..2], None, git).is_none());
    }

    #[test]
    fn an_older_engine_stands_for_the_workspace_folder_alone() {
        let chat = Chat {
            cwd: Some("/data/bots/b".into()),
            ..test_fixtures::chat()
        };
        let roots = fallback_roots(&chat, "Billing");
        assert_eq!(roots, vec![root(None, "Billing", "/data/bots/b")]);
        // The picker then has nothing to offer and Files shows that folder.
        assert_eq!(pick(&roots, None, |_| true).unwrap().space_id, None);
        assert!(fallback_roots(&test_fixtures::chat(), "Billing").is_empty());
    }

    #[test]
    fn relative_paths_try_the_chat_folder_first_then_each_project() {
        let roots = roots();
        assert_eq!(
            candidates(&roots, "src/main.rs"),
            vec![
                (0, "src/main.rs".to_string()),
                (1, "src/main.rs".to_string()),
                (2, "src/main.rs".to_string()),
            ]
        );
        // A `../` out of every root.
        assert!(candidates(&roots, "../../../etc/hosts").is_empty());
    }

    #[test]
    fn absolute_paths_open_only_inside_a_root() {
        let roots = roots();
        assert_eq!(
            candidates(&roots, "/src/web/app/page.tsx"),
            vec![(2, "app/page.tsx".to_string())]
        );
        assert_eq!(candidates(&roots, "/src/api"), vec![(1, String::new())]);
        assert_eq!(
            candidates(&roots, "/data/bots/b/notes.md"),
            vec![(0, "notes.md".to_string())]
        );
        // Outside every root (a sibling with a shared prefix included).
        assert!(candidates(&roots, "/etc/hosts").is_empty());
        assert!(candidates(&roots, "/src/website/a.rs").is_empty());
        assert!(candidates(&roots, "/src").is_empty());
    }

    #[test]
    fn nested_roots_resolve_to_the_innermost() {
        let roots = vec![
            root(None, "Billing", "/data/bots/b"),
            root(Some("mono"), "mono", "/src/mono"),
            root(Some("pkg"), "pkg", "/src/mono/pkg"),
        ];
        let (found, relative) = containing(&roots, "/src/mono/pkg/lib.rs").unwrap();
        assert_eq!((found.name.as_str(), relative.as_str()), ("pkg", "lib.rs"));
        let (found, relative) = containing(&roots, "/src/mono/README.md").unwrap();
        assert_eq!(
            (found.name.as_str(), relative.as_str()),
            ("mono", "README.md")
        );
    }

    #[test]
    fn a_resolved_reference_round_trips_through_its_absolute_path() {
        let roots = roots();
        let joined = join(&roots[2], "app/page.tsx");
        assert_eq!(joined, "/src/web/app/page.tsx");
        let (found, relative) = containing(&roots, &joined).unwrap();
        assert_eq!(found.space_id.as_deref(), Some("web"));
        assert_eq!(relative, "app/page.tsx");
        assert_eq!(display(found, &relative), "web/app/page.tsx");
        assert_eq!(join(&roots[1], ""), "/src/api");
    }

    #[test]
    fn the_list_key_follows_the_grant() {
        let bot = cypher_proto::Bot {
            scope: cypher_proto::BotScope {
                projects: cypher_proto::ProjectGrant::Selected {
                    space_ids: vec!["api".into()],
                },
                ..Default::default()
            },
            ..test_fixtures::bot()
        };
        let chat = Chat {
            id: "bot-chat".into(),
            bot: Some(BotChat::owner("b")),
            ..test_fixtures::chat()
        };
        let api = cypher_proto::Space {
            id: "api".into(),
            path: "/src/api".into(),
            ..test_fixtures::space()
        };
        let web = cypher_proto::Space {
            id: "web".into(),
            path: "/src/web".into(),
            ..test_fixtures::space()
        };
        let spaces = vec![api.clone(), web.clone()];
        let key = list_key(&chat, std::slice::from_ref(&bot), &spaces).unwrap();
        // An ungranted project changing does not list again.
        let moved_web = vec![
            api.clone(),
            cypher_proto::Space {
                path: "/elsewhere".into(),
                ..web.clone()
            },
        ];
        assert_eq!(
            list_key(&chat, std::slice::from_ref(&bot), &moved_web).unwrap(),
            key
        );
        // Granting another project does.
        let wider = cypher_proto::Bot {
            scope: cypher_proto::BotScope {
                projects: cypher_proto::ProjectGrant::All,
                ..Default::default()
            },
            ..bot.clone()
        };
        assert_ne!(list_key(&chat, &[wider], &spaces).unwrap(), key);
        // Not a workspace chat: a session without a folder has no list key,
        // while a session with a folder lists its roots (including persisted
        // read-only grants).
        assert!(list_key(&test_fixtures::chat(), std::slice::from_ref(&bot), &spaces).is_none());
        let session = Chat {
            id: "sess-1".into(),
            cwd: Some("/work/repo".into()),
            space_id: Some("api".into()),
            ..test_fixtures::chat()
        };
        let session_key = list_key(&session, std::slice::from_ref(&bot), &spaces).unwrap();
        assert!(session_key.starts_with("session|sess-1|"));
        let memory = Chat {
            memory: Some(cypher_proto::MemoryChat {
                store_id: "store-1".into(),
                scope: cypher_proto::MemoryScope::You,
                pass_id: "pass-1".into(),
                topic: None,
            }),
            ..session
        };
        assert!(list_key(&memory, &[bot], &spaces).is_none());
    }

    #[test]
    fn read_only_roots_are_excluded_from_pick_and_relative_candidates_but_match_absolute_paths() {
        let mut list = roots();
        list.push(ChatFileRoot {
            space_id: None,
            grant_id: Some("grant-tmp".into()),
            read_only: true,
            name: "tmp".into(),
            path: "/private/tmp".into(),
            checkout_id: Some("co-fake".into()),
        });
        // `pick` never returns a read_only root even if it is the only root.
        assert!(pick(&list[3..], None, |_| true).is_none());
        assert_eq!(pick(&list, Some(&None), |_| true).unwrap().name, "Billing");

        // Relative candidates skip read_only roots.
        assert_eq!(
            candidates(&list, "src/main.rs"),
            vec![
                (0, "src/main.rs".to_string()),
                (1, "src/main.rs".to_string()),
                (2, "src/main.rs".to_string()),
            ]
        );

        // Absolute paths match both canonical /private/tmp and symlink /tmp.
        assert_eq!(
            candidates(&list, "/tmp/shot.png"),
            vec![(3, "shot.png".to_string())]
        );
        assert_eq!(
            candidates(&list, "/private/tmp/shot.png"),
            vec![(3, "shot.png".to_string())]
        );
        // Sibling prefixes and traversals are still rejected.
        assert!(candidates(&list, "/tmp2/shot.png").is_empty());
        assert!(candidates(&list, "/tmp/../etc/passwd").is_empty());

        // Nested /private/tmp/shots wins over /private/tmp even via /tmp/shots.
        list.push(ChatFileRoot {
            space_id: None,
            grant_id: Some("grant-shots".into()),
            read_only: true,
            name: "shots".into(),
            path: "/private/tmp/shots".into(),
            checkout_id: None,
        });
        let (found, rel) = containing(&list, "/tmp/shots/a.png").unwrap();
        assert_eq!(found.grant_id.as_deref(), Some("grant-shots"));
        assert_eq!(rel, "a.png");
    }

    #[test]
    fn macos_aliases_and_remote_home_inference() {
        assert_eq!(macos_path_alias("/private/tmp").as_deref(), Some("/tmp"));
        assert_eq!(
            macos_path_alias("/private/tmp/shots/").as_deref(),
            Some("/tmp/shots")
        );
        assert_eq!(macos_path_alias("/tmp").as_deref(), Some("/private/tmp"));
        assert_eq!(
            macos_path_alias("/var/folders/x/T").as_deref(),
            Some("/private/var/folders/x/T")
        );
        assert_eq!(
            macos_path_alias("/private/var/folders/x/T").as_deref(),
            Some("/var/folders/x/T")
        );
        assert_eq!(macos_path_alias("/Users/alice/Desktop"), None);

        assert_eq!(
            infer_home("~/code/app", "/Users/alice/code/app").as_deref(),
            Some("/Users/alice")
        );
        assert_eq!(
            infer_home("~/code/app/", "/Users/alice/code/app/").as_deref(),
            Some("/Users/alice")
        );
        assert_eq!(
            infer_home("~", "/Users/alice").as_deref(),
            Some("/Users/alice")
        );
        assert_eq!(infer_home("/srv/app", "/srv/app"), None);
        assert_eq!(infer_home("~/app", "/app"), None);
    }
}
