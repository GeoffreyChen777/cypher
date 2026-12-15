//! Quick chats: sessions that run in a throwaway folder instead of a project.
//!
//! A quick chat is an ordinary project-less chat whose `cwd` is a scratch
//! folder the HOST creates under its temp directory:
//! `<temp>/cypher-scratch/<chat id>`. The folder shape IS the identity — no
//! synced schema field — so every device recognises a quick chat from the
//! row alone, and the host can verify a delete request names a folder it
//! minted before removing anything.

use std::path::{Path, PathBuf};

/// The directory under the host's temp dir that holds every scratch folder.
pub(crate) const SCRATCH_ROOT: &str = "cypher-scratch";

/// Chat ids become directory names: only the characters a client-minted
/// UUID uses are accepted, so a hostile id cannot escape the scratch root.
pub fn valid_scratch_chat_id(chat_id: &str) -> bool {
    !chat_id.is_empty()
        && chat_id.len() <= 64
        && chat_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `<temp>/cypher-scratch/<chat id>` for this host.
pub fn scratch_dir(temp: &Path, chat_id: &str) -> PathBuf {
    temp.join(SCRATCH_ROOT).join(chat_id)
}

/// The chat id a scratch cwd was minted for, when `cwd` has the scratch
/// shape (`…/cypher-scratch/<chat id>`, any temp root). `None` otherwise.
/// The same rule on every side: protocol/vectors/scratch-folder-v1.json
/// (pi-runtime/policy/scratch.ts, iOS `Chat.scratchChatId`).
pub fn scratch_chat_id(cwd: &str) -> Option<&str> {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    let (parent, id) = cwd.rsplit_once('/')?;
    let (_, root) = parent.rsplit_once('/')?;
    (root == SCRATCH_ROOT && valid_scratch_chat_id(id)).then_some(id)
}

/// Whether `cwd` is the scratch folder of chat `chat_id`.
pub fn is_scratch_cwd_for(cwd: &str, chat_id: &str) -> bool {
    scratch_chat_id(cwd) == Some(chat_id)
}

/// A sanitized org/user/profile folder segment (engine `profile.rs` `sanitize_path_id`, or `local`).
fn valid_store_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 128
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A bot id as a directory name (UUIDv4 in production; alphanumeric, `-` and `_` in fixtures).
fn valid_bot_folder_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// A memory store id (`MemoryScope::store_id`: `mem-<kind>-…`).
fn valid_memory_store_id(id: &str) -> bool {
    id.len() > 4
        && id.len() <= 128
        && id.starts_with("mem-")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Extract `<id>` when `cwd` matches Cypher's store-scoped internal folder shape:
/// `<data>/orgs/<org>/<user>/<kind>/<id>` or `<data>/profiles/<name>/<kind>/<id>`.
/// Twin of `pi-runtime/policy/scratch.ts` `storeFolderId`.
fn store_folder_id<'a>(cwd: &'a str, kind: &str, valid_id: fn(&str) -> bool) -> Option<&'a str> {
    let trimmed = cwd.trim_end_matches(['/', '\\']);
    let (rest, prefix_min) = if let Some(rest) = trimmed.strip_prefix('/') {
        (rest, 1usize)
    } else {
        (trimmed.strip_prefix("~/")?, 0usize)
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    let n = parts.len();
    if n >= prefix_min + 5
        && parts[n - 5] == "orgs"
        && parts[n - 2] == kind
        && valid_store_segment(parts[n - 4])
        && valid_store_segment(parts[n - 3])
        && valid_id(parts[n - 1])
    {
        return Some(parts[n - 1]);
    }
    if n >= prefix_min + 4
        && parts[n - 4] == "profiles"
        && parts[n - 2] == kind
        && valid_store_segment(parts[n - 3])
        && valid_id(parts[n - 1])
    {
        return Some(parts[n - 1]);
    }
    None
}

/// The bot id a workspace bot folder was minted for when `cwd` matches Cypher's
/// bot-folder shape (`…/orgs/<org>/<user>/bots/<id>` or `…/profiles/<name>/bots/<id>`).
/// Twin of `pi-runtime/policy/scratch.ts` `workspaceBotId`.
pub fn workspace_bot_id(cwd: &str) -> Option<&str> {
    store_folder_id(cwd, "bots", valid_bot_folder_id)
}

/// The store id a memory-pass folder was minted for when `cwd` matches Cypher's
/// memory-pass folder shape (`…/orgs/<org>/<user>/memory/mem-…` or `…/profiles/<name>/memory/mem-…`).
/// Twin of `pi-runtime/policy/scratch.ts` `memoryPassStoreId`.
pub fn memory_store_id(cwd: &str) -> Option<&str> {
    store_folder_id(cwd, "memory", valid_memory_store_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_shape_round_trips_and_rejects_impostors() {
        let dir = scratch_dir(Path::new("/tmp"), "0a1b-2c3d");
        assert_eq!(dir, PathBuf::from("/tmp/cypher-scratch/0a1b-2c3d"));
        assert_eq!(scratch_chat_id(&dir.to_string_lossy()), Some("0a1b-2c3d"));
        assert_eq!(
            scratch_chat_id("/tmp/cypher-scratch/0a1b-2c3d/"),
            Some("0a1b-2c3d")
        );
        assert!(is_scratch_cwd_for(
            "/var/folders/x/T/cypher-scratch/abc",
            "abc"
        ));
        assert!(!is_scratch_cwd_for(
            "/var/folders/x/T/cypher-scratch/abc",
            "abd"
        ));
        for cwd in [
            "~",
            "/home/u/repo",
            "/tmp/cypher-scratch",
            "/tmp/cypher-scratch/",
            "/tmp/cypher-scratch/../etc",
            "/tmp/cypher-scratch/a b",
            "/tmp/not-scratch/abc",
            "cypher-scratch/abc",
        ] {
            assert_eq!(scratch_chat_id(cwd), None, "{cwd}");
        }
        assert!(!valid_scratch_chat_id(""));
        assert!(!valid_scratch_chat_id(".."));
        assert!(!valid_scratch_chat_id("a/b"));
        assert!(valid_scratch_chat_id(
            "5bf43542-a012-452c-b663-35305054272f"
        ));
    }

    /// The shared table: the policy and the iOS app read scratch folders by
    /// the same rows.
    #[test]
    fn the_shared_scratch_folder_vectors_read_the_same_here() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../protocol/vectors/scratch-folder-v1.json"
        ))
        .expect("scratch-folder-v1.json");
        let cases = vectors["cases"].as_array().expect("cases");
        assert!(cases.len() >= 10);
        for case in cases {
            let path = case["path"].as_str().expect("path");
            assert_eq!(scratch_chat_id(path), case["chatId"].as_str(), "{path:?}");
        }
    }

    #[test]
    fn workspace_bot_and_memory_folder_shapes_match_and_reject_impostors() {
        let uuid = "29050547-3f26-4126-bb5d-d1b1d13fbb4d";
        assert_eq!(
            workspace_bot_id(&format!("/Users/me/.cypher/orgs/org-1/user-1/bots/{uuid}")),
            Some(uuid)
        );
        assert_eq!(
            workspace_bot_id(&format!("~/.cypher/orgs/org_1/user_1/bots/{uuid}/")),
            Some(uuid)
        );
        assert_eq!(
            workspace_bot_id(&format!("/tmp/dev/profiles/local/bots/{uuid}")),
            Some(uuid)
        );
        assert_eq!(
            workspace_bot_id("~/profiles/local/bots/bot_1"),
            Some("bot_1")
        );
        for cwd in [
            "~",
            "/Users/me/src/29050547-3f26-4126-bb5d-d1b1d13fbb4d",
            "/orgs/org-1/user-1/bots/bot-1",
            "/profiles/local/bots/bot-1",
            "orgs/org-1/user-1/bots/bot-1",
            "profiles/local/bots/bot-1",
            "/Users/me/.cypher/orgs/org-1/bots/bot-1",
            "/Users/me/.cypher/orgs/org-1/user-1/bots/bot-1/sub",
            "/Users/me/.cypher/orgs/../user-1/bots/bot-1",
            "/Users/me/.cypher/profiles/local/bots/a b",
            "/Users/me/.cypher/profiles/local/bots/..",
        ] {
            assert_eq!(workspace_bot_id(cwd), None, "{cwd}");
        }

        let store = "mem-w-29050547-3f26-4126-bb5d-d1b1d13fbb4d";
        assert_eq!(
            memory_store_id(&format!(
                "/Users/me/.cypher/orgs/org-1/user-1/memory/{store}"
            )),
            Some(store)
        );
        assert_eq!(
            memory_store_id("~/.cypher/profiles/local/memory/mem-u-abcdef01/"),
            Some("mem-u-abcdef01")
        );
        for cwd in [
            "/Users/me/src/profiles/local/memory/notes",
            "/Users/me/.cypher/orgs/org-1/user-1/memory/mem-",
            "/memory/mem-u-1234",
            "/Users/me/.cypher/orgs/org-1/user-1/bots/mem-w-1234",
        ] {
            assert_eq!(memory_store_id(cwd), None, "{cwd}");
        }
    }
}
