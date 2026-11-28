//! Claude Code's transcript store, as the engine reads it (docs/design/
//! runtimes.md §9, §10): `<root>/projects/<cwd key>/<id>.jsonl` plus the
//! driver's policy sidecar `<id>.cypher.jsonl` next to it. `<root>` is CC's
//! default `~/.claude` (D2's fallback; the driver never sets a config dir).
//!
//! The §9 fork map is read from the transcript itself: our `SDKUserMessage`
//! uuid is the transcript uuid of the user entry (probe 4c), so the last
//! top-level assistant entry before it is where "edit that message" resumes
//! (`resumeSessionAt`), and the transcript's last assistant entry is where a
//! fork after the newest answer resumes. A fork re-maps every uuid, so a
//! forked chat reads its own transcript the same way.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The policy sidecar's Fast mode state entry (`features/fast-mode.ts`
/// `STATE_ENTRY_TYPE`, Pi's own entry name).
pub const FAST_STATE_ENTRY: &str = "gpt-fast-pi.state";

/// A chat id as one file name (the harness's per-chat state rule).
pub fn safe_name(id: &str) -> String {
    super::spawn::safe_component(id)
}

/// CC's default store (`~/.claude`).
pub fn default_root() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".claude"))
}

/// CC's project key for a cwd: every character outside `[A-Za-z0-9]`
/// becomes `-` (the driver's `transcriptDir`, CC's own rule for paths up to
/// 200 characters; longer ones get a hash suffix there, not derived here).
pub fn cwd_key(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

pub fn project_dir(root: &Path, cwd: &str) -> PathBuf {
    root.join("projects").join(cwd_key(cwd))
}

pub fn transcript_file(root: &Path, cwd: &str, session_id: &str) -> PathBuf {
    project_dir(root, cwd).join(format!("{session_id}.jsonl"))
}

pub fn sidecar_file(root: &Path, cwd: &str, session_id: &str) -> PathBuf {
    project_dir(root, cwd).join(format!("{session_id}.cypher.jsonl"))
}

/// A chat's staged sidecar before its first session: what its switches were
/// set to before any prompt (a `/scripts off` first) waits there until CC
/// names the session, then the driver moves it into `<id>.cypher.jsonl`
/// (`claude-host.ts` `stagedSidecarName`, the same name). `None` for an id
/// that is not one plain file name: the driver stages nothing for it.
pub fn staged_sidecar_file(root: &Path, cwd: &str, chat_id: &str) -> Option<PathBuf> {
    let plain = !chat_id.is_empty()
        && chat_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    plain.then(|| project_dir(root, cwd).join(format!("cypher-chat-{chat_id}.cypher.jsonl")))
}

/// One top-level entry of a CC transcript (sidechains and bookkeeping
/// lines skipped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub uuid: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A user entry with text (our sends: uuid = the Cypher message id).
    UserPrompt,
    /// A user entry carrying only tool results.
    ToolResult,
    Assistant,
}

/// The transcript's user/assistant entries in file order.
pub fn entries(path: &Path) -> std::io::Result<Vec<Entry>> {
    let file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(uuid) = value.get("uuid").and_then(Value::as_str) else {
            continue;
        };
        let kind = match value.get("type").and_then(Value::as_str) {
            Some("assistant") => EntryKind::Assistant,
            Some("user") => {
                let content = value.pointer("/message/content");
                let only_results = content.and_then(Value::as_array).is_some_and(|parts| {
                    !parts.is_empty()
                        && parts
                            .iter()
                            .all(|p| p.get("type").and_then(Value::as_str) == Some("tool_result"))
                });
                if only_results {
                    EntryKind::ToolResult
                } else {
                    EntryKind::UserPrompt
                }
            }
            _ => continue,
        };
        out.push(Entry {
            uuid: uuid.to_owned(),
            kind,
        });
    }
    Ok(out)
}

/// Where a fork of this transcript resumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkPoint {
    /// Nothing before the cut: the fork starts a fresh session.
    Empty,
    /// Resume at this assistant uuid (`resumeSessionAt`) with `forkSession`.
    At(String),
}

/// "Edit / fork before user message `user_uuid`": the last assistant entry
/// before it. `None` when the transcript does not hold that message (it was
/// never sent to this session: the boundary is not representable).
pub fn fork_before_user(entries: &[Entry], user_uuid: &str) -> Option<ForkPoint> {
    let at = entries
        .iter()
        .position(|e| e.kind == EntryKind::UserPrompt && e.uuid == user_uuid)?;
    Some(
        entries[..at]
            .iter()
            .rev()
            .find(|e| e.kind == EntryKind::Assistant)
            .map_or(ForkPoint::Empty, |e| ForkPoint::At(e.uuid.clone())),
    )
}

/// "Fork after the newest answer": the transcript's last assistant entry.
pub fn fork_at_end(entries: &[Entry]) -> ForkPoint {
    entries
        .iter()
        .rev()
        .find(|e| e.kind == EntryKind::Assistant)
        .map_or(ForkPoint::Empty, |e| ForkPoint::At(e.uuid.clone()))
}

/// The chat's Fast mode as its sidecar last recorded it (`None`: never
/// toggled, so the agent default stands).
pub fn sidecar_fast_mode(path: &Path) -> Option<bool> {
    sidecar_switch(path, FAST_STATE_ENTRY)
}

/// A per-chat switch as the sidecar last recorded it: the `data.enabled` of
/// its last `entry` (Fast mode's state, `/orchestrate`'s `orchestrator-mode`,
/// the entries Pi's plugins keep in a Pi session). `None`: never recorded.
pub fn sidecar_switch(path: &Path, entry: &str) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut fast = None;
    for line in text.lines() {
        if !line.contains(entry) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // The driver writes `{type, data}`; Pi's own `{type:"custom",
        // customType, data}` is read too.
        let kind = value
            .get("customType")
            .or_else(|| value.get("type"))
            .and_then(Value::as_str);
        if kind == Some(entry)
            && let Some(enabled) = value.pointer("/data/enabled").and_then(Value::as_bool)
        {
            fast = Some(enabled);
        }
    }
    fast
}

/// Host change (§8): copy a session's transcript and sidecar from one cwd's
/// project dir to another's, so CC resumes it by id under the new cwd.
/// Existing files at the target are kept (a resume there already wrote
/// them). Returns the files copied.
pub fn copy_session(
    root: &Path,
    session_id: &str,
    from_cwd: &str,
    to_cwd: &str,
) -> std::io::Result<Vec<PathBuf>> {
    copy_session_between(root, root, session_id, from_cwd, to_cwd)
}

/// [`copy_session`] across two stores (another device's `~/.claude`
/// mounted or fetched to `from_root`).
pub fn copy_session_between(
    from_root: &Path,
    to_root: &Path,
    session_id: &str,
    from_cwd: &str,
    to_cwd: &str,
) -> std::io::Result<Vec<PathBuf>> {
    if session_id.is_empty() || session_id.contains(['/', '\\']) || session_id.starts_with('.') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a CC session id",
        ));
    }
    let source = transcript_file(from_root, from_cwd, session_id);
    if !source.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no transcript at {}", source.display()),
        ));
    }
    let target_dir = project_dir(to_root, to_cwd);
    std::fs::create_dir_all(&target_dir)?;
    let mut copied = Vec::new();
    for (from, to) in [
        (source, transcript_file(to_root, to_cwd, session_id)),
        (
            sidecar_file(from_root, from_cwd, session_id),
            sidecar_file(to_root, to_cwd, session_id),
        ),
    ] {
        if from == to || !from.is_file() || to.exists() {
            continue;
        }
        let partial = to.with_extension("jsonl.partial");
        std::fs::copy(&from, &partial)?;
        std::fs::rename(&partial, &to)?;
        copied.push(to);
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(value: Value) -> String {
        format!("{value}\n")
    }

    fn transcript() -> String {
        [
            json!({"type":"queue-operation","operation":"enqueue"}),
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"first"}}),
            json!({"type":"assistant","uuid":"a1","message":{"content":[{"type":"text","text":"x"}]}}),
            json!({"type":"assistant","uuid":"a1b","message":{"content":[{"type":"tool_use","id":"t"}]}}),
            json!({"type":"user","uuid":"r1","message":{"content":[{"type":"tool_result","tool_use_id":"t"}]}}),
            json!({"type":"assistant","uuid":"a1c","isSidechain":true}),
            json!({"type":"assistant","uuid":"a2","message":{"content":[{"type":"text","text":"done"}]}}),
            json!({"type":"user","uuid":"u2","message":{"role":"user","content":[{"type":"text","text":"second"}]}}),
            json!({"type":"assistant","uuid":"a3","message":{"content":[{"type":"text","text":"ok"}]}}),
        ]
        .into_iter()
        .map(line)
        .collect()
    }

    #[test]
    fn a_chat_with_no_session_stages_its_sidecar_under_the_driver_s_name() {
        let root = Path::new("/r/.claude");
        assert_eq!(
            staged_sidecar_file(root, "/home/b/work/proj", "chat-1_A"),
            Some(PathBuf::from(
                "/r/.claude/projects/-home-b-work-proj/cypher-chat-chat-1_A.cypher.jsonl"
            ))
        );
        assert_eq!(staged_sidecar_file(root, "/w", "../x"), None);
        assert_eq!(staged_sidecar_file(root, "/w", ""), None);
    }

    #[test]
    fn cwd_key_is_cc_s_project_key() {
        assert_eq!(
            cwd_key("/Users/me/my repo/.cypher_x"),
            "-Users-me-my-repo--cypher-x"
        );
        assert_eq!(
            transcript_file(Path::new("/h/.claude"), "/a/b", "s1"),
            PathBuf::from("/h/.claude/projects/-a-b/s1.jsonl")
        );
    }

    #[test]
    fn the_fork_map_comes_from_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, transcript()).unwrap();
        let entries = entries(&path).unwrap();
        assert!(entries.iter().all(|e| e.uuid != "a1c"), "sidechain skipped");
        assert_eq!(
            fork_before_user(&entries, "u2"),
            Some(ForkPoint::At("a2".into())),
            "editing turn 2 resumes at turn 1's last assistant entry"
        );
        assert_eq!(fork_before_user(&entries, "u1"), Some(ForkPoint::Empty));
        assert_eq!(
            fork_before_user(&entries, "r1"),
            None,
            "a tool result is no prompt"
        );
        assert_eq!(fork_before_user(&entries, "nope"), None);
        assert_eq!(fork_at_end(&entries), ForkPoint::At("a3".into()));
    }

    #[test]
    fn sidecar_fast_mode_is_the_last_state_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.cypher.jsonl");
        assert_eq!(sidecar_fast_mode(&path), None);
        std::fs::write(
            &path,
            [
                json!({"type":"cypher-fast-mode.requested","data":{"enabled":true}}),
                json!({"type":FAST_STATE_ENTRY,"data":{"version":1,"enabled":true}}),
                json!({"type":"policy","data":{"enabled":false}}),
            ]
            .into_iter()
            .map(line)
            .collect::<String>(),
        )
        .unwrap();
        assert_eq!(sidecar_fast_mode(&path), Some(true));
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(&line(
            json!({"type":FAST_STATE_ENTRY,"data":{"version":1,"enabled":false}}),
        ));
        std::fs::write(&path, text).unwrap();
        assert_eq!(sidecar_fast_mode(&path), Some(false));
    }

    #[test]
    fn host_change_copies_transcript_and_sidecar_to_the_new_cwd_key() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".claude");
        let from = transcript_file(&root, "/Users/a/proj", "sid-1");
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        std::fs::write(&from, transcript()).unwrap();
        std::fs::write(sidecar_file(&root, "/Users/a/proj", "sid-1"), "{}\n").unwrap();

        let copied = copy_session(&root, "sid-1", "/Users/a/proj", "/home/b/work/proj").unwrap();
        assert_eq!(copied.len(), 2);
        let to = root.join("projects/-home-b-work-proj/sid-1.jsonl");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), transcript());
        assert!(
            root.join("projects/-home-b-work-proj/sid-1.cypher.jsonl")
                .is_file()
        );
        assert!(from.is_file(), "the source stays");
        // Idempotent; an existing target is never overwritten.
        std::fs::write(&to, "resumed there\n").unwrap();
        assert!(
            copy_session(&root, "sid-1", "/Users/a/proj", "/home/b/work/proj")
                .unwrap()
                .is_empty()
        );
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "resumed there\n");
        // Across stores, and refusals.
        let other = dir.path().join("other/.claude");
        assert_eq!(
            copy_session_between(&root, &other, "sid-1", "/Users/a/proj", "/w")
                .unwrap()
                .len(),
            2
        );
        assert!(copy_session(&root, "../x", "/Users/a/proj", "/w").is_err());
        assert!(copy_session(&root, "missing", "/Users/a/proj", "/w").is_err());
    }
}
