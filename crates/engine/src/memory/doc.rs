//! A memory store's Loro doc (docs/design/memory.md §2).
//!
//! Every container is a ROOT container, which two devices can create at
//! once without conflict (a child container made concurrently under one map
//! key keeps only one side):
//!
//! - `memoryFiles`: path → file metadata (JSON: author, times). A path is a
//!   file while it has an entry here.
//! - `mem:<path>` (with `/` as `|`, root names may not hold `/`): the file's
//!   text, a `LoroText`, so concurrent edits merge by character. Deleting a
//!   file empties its text and drops its entry; recreating it reuses both.
//! - `memoryPending`: id → a held write (JSON [`MemoryPending`]).
//! - `memoryChanges`: the change log, oldest first (JSON [`MemoryChange`]).
//! - `memoryReads`: path → when a run last read the file (ms). Apart from
//!   the file's metadata, so marking a read never races a write's author
//!   and times on another device, and is never a change of the file.
//!
//! A store's archive (docs/design/memory-reclaim.md) is a doc of its own
//! with the same containers: its files keep the metadata they had in the
//! store, plus when and by which pass they were moved (`archivedAt`,
//! `archivedBy`).
//!
//! The chat schema's own `meta` map, written when the doc host first makes
//! the doc, is never read here.

use loro::{Frontiers, LoroDoc, LoroList, LoroMap, LoroText, LoroValue, UpdateOptions};
use serde::{Deserialize, Serialize};

use cypher_proto::{
    MEMORY_CHANGES_MAX, MEMORY_INDEX, MemoryAction, MemoryAuthor, MemoryChange, MemoryFile,
    MemoryPending,
};

use crate::EngineError;

const FILES: &str = "memoryFiles";
const PENDING: &str = "memoryPending";
const CHANGES: &str = "memoryChanges";
const READS: &str = "memoryReads";
const TEXT_PREFIX: &str = "mem:";

/// A file's metadata entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileMeta {
    #[serde(default)]
    author: MemoryAuthor,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    /// In an archive: when, and by which pass, it was moved there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived_by: Option<String>,
}

fn json<T: Serialize>(value: &T) -> Result<String, EngineError> {
    serde_json::to_string(value).map_err(loro_err)
}

fn loro_err(err: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("memory doc: {err}"))
}

/// The doc's version, hex: what an undo checks out.
pub(super) fn version_hex(doc: &LoroDoc) -> String {
    hex(&doc.oplog_frontiers().encode())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// One store's doc, read and written through its root containers. Callers
/// serialize writes per store and commit through [`StoreDoc::commit`].
pub(super) struct StoreDoc<'a> {
    doc: &'a LoroDoc,
}

impl<'a> StoreDoc<'a> {
    pub(super) fn new(doc: &'a LoroDoc) -> Self {
        Self { doc }
    }

    pub(super) fn raw(&self) -> &'a LoroDoc {
        self.doc
    }

    fn files(&self) -> LoroMap {
        self.doc.get_map(FILES)
    }

    fn text(&self, path: &str) -> LoroText {
        self.doc
            .get_text(format!("{TEXT_PREFIX}{}", path.replace('/', "|")))
    }

    fn meta_of(&self, path: &str) -> Option<FileMeta> {
        match self.files().get(path)?.into_value().ok()? {
            LoroValue::String(json) => serde_json::from_str(&json).ok(),
            _ => None,
        }
    }

    /// Every file, `MEMORY.md` first, then by path.
    pub(super) fn files_list(&self) -> Vec<MemoryFile> {
        let mut paths: Vec<String> = Vec::new();
        self.files().for_each(|key, _| paths.push(key.to_string()));
        let mut files: Vec<MemoryFile> = paths
            .into_iter()
            .filter_map(|path| self.file(&path))
            .collect();
        files.sort_by(|a, b| {
            (a.path != MEMORY_INDEX)
                .cmp(&(b.path != MEMORY_INDEX))
                .then(a.path.cmp(&b.path))
        });
        files
    }

    pub(super) fn file(&self, path: &str) -> Option<MemoryFile> {
        let meta = self.meta_of(path)?;
        Some(MemoryFile {
            path: path.to_string(),
            text: self.text(path).to_string(),
            author: meta.author,
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            last_read_at: self.read_at(path),
            archived_at: meta.archived_at,
        })
    }

    /// The pass that moved `path` into this archive.
    pub(super) fn archived_by(&self, path: &str) -> Option<String> {
        self.meta_of(path)?.archived_by
    }

    fn reads(&self) -> LoroMap {
        self.doc.get_map(READS)
    }

    fn read_at(&self, path: &str) -> Option<i64> {
        match self.reads().get(path)?.into_value().ok()? {
            LoroValue::I64(at) => Some(at),
            _ => None,
        }
    }

    /// Note that a run read `paths` at `now`, for each file not marked
    /// within `gap_ms` (a read every few seconds is one write an hour);
    /// how many were marked. Nothing else of the file changes; the caller
    /// commits.
    pub(super) fn mark_read(
        &self,
        paths: &[String],
        now: i64,
        gap_ms: i64,
    ) -> Result<usize, EngineError> {
        let mut marked = 0;
        for path in paths {
            if self.meta_of(path).is_none()
                || self.read_at(path).is_some_and(|at| now - at < gap_ms)
            {
                continue;
            }
            self.reads().insert(path, now).map_err(loro_err)?;
            marked += 1;
        }
        Ok(marked)
    }

    /// Create or replace `path`'s text, merged as a diff into the text
    /// container so a concurrent edit elsewhere in the file survives.
    pub(super) fn put(
        &self,
        path: &str,
        text: &str,
        author: &MemoryAuthor,
        now: i64,
    ) -> Result<(), EngineError> {
        let created_at = self
            .meta_of(path)
            .map_or(now, |meta| meta.created_at.max(1).min(now));
        self.set_text(path, text)?;
        let meta = FileMeta {
            author: author.clone(),
            created_at,
            updated_at: now,
            archived_at: None,
            archived_by: None,
        };
        self.files().insert(path, json(&meta)?).map_err(loro_err)?;
        Ok(())
    }

    /// Write `file` as it is, its author, times and read mark included
    /// (a note moved into or out of an archive), noting the move when
    /// `archived` says by which pass and when.
    pub(super) fn put_file(
        &self,
        file: &MemoryFile,
        archived: Option<(i64, &str)>,
    ) -> Result<(), EngineError> {
        self.set_text(&file.path, &file.text)?;
        let meta = FileMeta {
            author: file.author.clone(),
            created_at: file.created_at,
            updated_at: file.updated_at,
            archived_at: archived.map(|(at, _)| at),
            archived_by: archived.map(|(_, by)| by.to_string()),
        };
        self.files()
            .insert(&file.path, json(&meta)?)
            .map_err(loro_err)?;
        match file.last_read_at {
            Some(at) => self.reads().insert(&file.path, at).map_err(loro_err)?,
            None if self.read_at(&file.path).is_some() => {
                self.reads().delete(&file.path).map_err(loro_err)?
            }
            None => {}
        }
        Ok(())
    }

    /// Replace `path`'s text, merged as a diff.
    fn set_text(&self, path: &str, text: &str) -> Result<(), EngineError> {
        let container = self.text(path);
        if container.to_string() != text
            && container
                .update(
                    text,
                    UpdateOptions {
                        timeout_ms: Some(500.0),
                        use_refined_diff: true,
                    },
                )
                .is_err()
        {
            // A diff too slow to compute: replace the whole text.
            let len = container.len_unicode();
            container.delete(0, len).map_err(loro_err)?;
            container.insert(0, text).map_err(loro_err)?;
        }
        Ok(())
    }

    pub(super) fn remove(&self, path: &str) -> Result<(), EngineError> {
        let container = self.text(path);
        let len = container.len_unicode();
        if len > 0 {
            container.delete(0, len).map_err(loro_err)?;
        }
        self.files().delete(path).map_err(loro_err)?;
        if self.read_at(path).is_some() {
            self.reads().delete(path).map_err(loro_err)?;
        }
        Ok(())
    }

    pub(super) fn pending(&self) -> Vec<MemoryPending> {
        let mut out: Vec<MemoryPending> = Vec::new();
        self.doc.get_map(PENDING).for_each(|_, value| {
            if let Some(LoroValue::String(json)) = value.into_value().ok()
                && let Ok(pending) = serde_json::from_str(&json)
            {
                out.push(pending);
            }
        });
        out.sort_by(|a, b| a.at.cmp(&b.at).then(a.id.cmp(&b.id)));
        out
    }

    pub(super) fn hold(&self, pending: &MemoryPending) -> Result<(), EngineError> {
        self.doc
            .get_map(PENDING)
            .insert(&pending.id, json(pending)?)
            .map_err(loro_err)?;
        Ok(())
    }

    pub(super) fn release(&self, id: &str) -> Result<(), EngineError> {
        self.doc.get_map(PENDING).delete(id).map_err(loro_err)?;
        Ok(())
    }

    fn changes_list(&self) -> LoroList {
        self.doc.get_list(CHANGES)
    }

    /// The change log, newest first.
    pub(super) fn changes(&self) -> Vec<MemoryChange> {
        let list = self.changes_list();
        let mut out: Vec<MemoryChange> = (0..list.len())
            .filter_map(|i| match list.get(i)?.into_value().ok()? {
                LoroValue::String(json) => serde_json::from_str(&json).ok(),
                _ => None,
            })
            .collect();
        out.reverse();
        out
    }

    /// Append to the log, dropping the oldest past [`MEMORY_CHANGES_MAX`].
    pub(super) fn log(&self, change: &MemoryChange) -> Result<(), EngineError> {
        let list = self.changes_list();
        list.push(json(change)?).map_err(loro_err)?;
        let over = list.len().saturating_sub(MEMORY_CHANGES_MAX);
        if over > 0 {
            list.delete(0, over).map_err(loro_err)?;
        }
        Ok(())
    }

    /// Mark logged changes undone (by id).
    pub(super) fn mark_undone(&self, ids: &[String]) -> Result<(), EngineError> {
        let list = self.changes_list();
        for i in 0..list.len() {
            let Some(LoroValue::String(stored)) = list.get(i).and_then(|v| v.into_value().ok())
            else {
                continue;
            };
            let Ok(mut change) = serde_json::from_str::<MemoryChange>(&stored) else {
                continue;
            };
            if ids.contains(&change.id) && !change.undone {
                change.undone = true;
                list.delete(i, 1).map_err(loro_err)?;
                list.insert(i, json(&change)?).map_err(loro_err)?;
            }
        }
        Ok(())
    }

    /// Fold the change log: an edit by the same author to the same file as
    /// the entry before it on that file joins that entry, which keeps its
    /// id, its "before" and its undo version (so Undo still puts the file
    /// back as it was before both) and takes the later time. Undone
    /// entries, undos and moves to the archive never fold, nor fold into.
    /// How many entries were folded away.
    pub(super) fn fold_log(&self) -> Result<usize, EngineError> {
        let list = self.changes_list();
        let entries: Vec<Option<MemoryChange>> = (0..list.len())
            .map(|i| match list.get(i)?.into_value().ok()? {
                LoroValue::String(json) => serde_json::from_str(&json).ok(),
                _ => None,
            })
            .collect();
        let foldable = |c: &MemoryChange| {
            !c.undone
                && c.archive.is_none()
                && c.undo.is_some()
                && matches!(
                    c.action,
                    MemoryAction::Create | MemoryAction::Edit | MemoryAction::Delete
                )
        };
        // Oldest first: the last kept entry per path, as an index into
        // `kept`.
        let mut kept: Vec<Option<MemoryChange>> = Vec::with_capacity(entries.len());
        let mut last_on: std::collections::HashMap<String, usize> = Default::default();
        let mut folded = 0usize;
        let mut changed: Vec<usize> = Vec::new();
        for entry in entries {
            let Some(change) = entry else {
                kept.push(None);
                continue;
            };
            let into = last_on.get(&change.path).copied().filter(|&ix| {
                kept[ix].as_ref().is_some_and(|prev| {
                    foldable(prev)
                        && foldable(&change)
                        && prev.author == change.author
                        && prev.action != MemoryAction::Delete
                        && change.action == MemoryAction::Edit
                })
            });
            match into {
                Some(ix) => {
                    let prev = kept[ix].as_mut().expect("checked");
                    let count = folded_count(prev) + 1 + folded_count(&change);
                    let base = strip_folded(&prev.summary, folded_count(prev)).to_string();
                    prev.summary = with_folded(&base, count);
                    prev.at = prev.at.max(change.at);
                    prev.owner_text |= change.owner_text;
                    if prev.untrusted.is_none() {
                        prev.untrusted = change.untrusted.clone();
                    }
                    if !changed.contains(&ix) {
                        changed.push(ix);
                    }
                    kept.push(None);
                    folded += 1;
                }
                None => {
                    last_on.insert(change.path.clone(), kept.len());
                    kept.push(Some(change));
                }
            }
        }
        if folded == 0 {
            return Ok(0);
        }
        // Rewrite the list: drop the folded entries (from the end, so the
        // indexes hold) and replace the entries they joined.
        let total = kept.len();
        for i in (0..total).rev() {
            let original = list
                .get(i)
                .and_then(|v| v.into_value().ok())
                .and_then(|v| match v {
                    LoroValue::String(json) => serde_json::from_str::<MemoryChange>(&json).ok(),
                    _ => None,
                });
            match (&kept[i], original) {
                (None, Some(_)) => list.delete(i, 1).map_err(loro_err)?,
                (Some(change), Some(_)) if changed.contains(&i) => {
                    list.delete(i, 1).map_err(loro_err)?;
                    list.insert(i, json(change)?).map_err(loro_err)?;
                }
                _ => {}
            }
        }
        Ok(folded)
    }

    /// Make this round of edits one commit (and so one sync batch).
    pub(super) fn commit(&self) {
        self.doc.commit();
    }

    /// The files as they were at `version` (from [`version_hex`]).
    pub(super) fn files_at(&self, version: &str) -> Result<Vec<MemoryFile>, EngineError> {
        let fork = self.fork(version)?;
        Ok(StoreDoc::new(&fork).files_list())
    }

    fn fork(&self, version: &str) -> Result<LoroDoc, EngineError> {
        let bytes = unhex(version).ok_or_else(|| loro_err("bad version"))?;
        let frontiers = Frontiers::decode(&bytes).map_err(loro_err)?;
        self.doc.fork_at(&frontiers).map_err(loro_err)
    }

    /// Put `paths` back exactly as they were at `version`: text, metadata
    /// (author, times, archive marks) and read mark; a path that had no
    /// file then is removed. Unlogged; the caller commits.
    pub(super) fn restore_at(&self, version: &str, paths: &[String]) -> Result<(), EngineError> {
        let fork = self.fork(version)?;
        let then = StoreDoc::new(&fork);
        for path in paths {
            match then.files().get(path).and_then(|v| v.into_value().ok()) {
                Some(LoroValue::String(meta)) => {
                    self.set_text(path, &then.text(path).to_string())?;
                    self.files()
                        .insert(path, meta.to_string())
                        .map_err(loro_err)?;
                    match then.read_at(path) {
                        Some(at) => self.reads().insert(path, at).map_err(loro_err)?,
                        None if self.read_at(path).is_some() => {
                            self.reads().delete(path).map_err(loro_err)?
                        }
                        None => {}
                    }
                }
                _ if self.meta_of(path).is_some() => self.remove(path)?,
                _ => {}
            }
        }
        Ok(())
    }
}

/// How many edits a folded log entry stands for besides its own, from
/// its summary ("Added 2 lines (+3 more edits)").
fn folded_count(change: &MemoryChange) -> usize {
    let Some(rest) = change.summary.strip_suffix(')') else {
        return 0;
    };
    let Some((_, tail)) = rest.rsplit_once(" (+") else {
        return 0;
    };
    let number = tail
        .strip_suffix(" more edits")
        .or_else(|| tail.strip_suffix(" more edit"));
    number.and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn strip_folded(summary: &str, count: usize) -> &str {
    if count == 0 {
        return summary;
    }
    summary
        .strip_suffix(&format!(
            " (+{count} more edit{})",
            if count == 1 { "" } else { "s" }
        ))
        .unwrap_or(summary)
}

fn with_folded(base: &str, count: usize) -> String {
    format!(
        "{base} (+{count} more edit{})",
        if count == 1 { "" } else { "s" }
    )
}

/// The whole doc, for tests that sync two copies.
#[cfg(test)]
pub(super) fn snapshot(doc: &LoroDoc) -> Vec<u8> {
    doc.export(loro::ExportMode::Snapshot).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn author() -> MemoryAuthor {
        MemoryAuthor::Owner
    }

    #[test]
    fn files_read_back_index_first() {
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        store.put("/zeta.md", "z", &author(), 5).unwrap();
        store.put(MEMORY_INDEX, "# Index", &author(), 6).unwrap();
        store.put("/alpha.md", "a", &author(), 7).unwrap();
        store.commit();
        let paths: Vec<String> = store.files_list().into_iter().map(|f| f.path).collect();
        assert_eq!(paths, ["/MEMORY.md", "/alpha.md", "/zeta.md"]);
        assert_eq!(store.file("/alpha.md").unwrap().text, "a");
        store.remove("/alpha.md").unwrap();
        assert!(store.file("/alpha.md").is_none());
        // Recreated, it starts empty, not with the old text.
        store.put("/alpha.md", "again", &author(), 8).unwrap();
        assert_eq!(store.file("/alpha.md").unwrap().text, "again");
        assert_eq!(store.file("/alpha.md").unwrap().created_at, 8);
    }

    #[test]
    fn two_devices_editing_one_file_keep_both_edits() {
        let a = LoroDoc::new();
        let b = LoroDoc::new();
        StoreDoc::new(&a)
            .put(MEMORY_INDEX, "- one\n- two\n", &author(), 1)
            .unwrap();
        a.commit();
        b.import(&snapshot(&a)).unwrap();
        StoreDoc::new(&a)
            .put(MEMORY_INDEX, "- one (a)\n- two\n", &author(), 2)
            .unwrap();
        a.commit();
        StoreDoc::new(&b)
            .put(MEMORY_INDEX, "- one\n- two (b)\n", &author(), 3)
            .unwrap();
        b.commit();
        a.import(&snapshot(&b)).unwrap();
        let text = StoreDoc::new(&a).file(MEMORY_INDEX).unwrap().text;
        assert_eq!(text, "- one (a)\n- two (b)\n");
    }

    #[test]
    fn concurrent_creates_of_one_path_merge() {
        let a = LoroDoc::new();
        let b = LoroDoc::new();
        StoreDoc::new(&a)
            .put("/x.md", "from a", &author(), 1)
            .unwrap();
        a.commit();
        StoreDoc::new(&b)
            .put("/x.md", "from b", &author(), 1)
            .unwrap();
        b.commit();
        a.import(&snapshot(&b)).unwrap();
        let text = StoreDoc::new(&a).file("/x.md").unwrap().text;
        assert!(
            text.contains("from a") && text.contains("from b"),
            "both sides kept: {text}"
        );
    }

    #[test]
    fn the_log_is_capped_and_newest_first() {
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        for i in 0..(MEMORY_CHANGES_MAX + 5) {
            store
                .log(&MemoryChange {
                    id: format!("c{i}"),
                    at: i as i64,
                    author: author(),
                    path: MEMORY_INDEX.into(),
                    action: cypher_proto::MemoryAction::Edit,
                    summary: String::new(),
                    before: None,
                    owner_text: false,
                    undo: None,
                    undone: false,
                    untrusted: None,
                    archive: None,
                })
                .unwrap();
        }
        let changes = store.changes();
        assert_eq!(changes.len(), MEMORY_CHANGES_MAX);
        assert_eq!(changes[0].id, format!("c{}", MEMORY_CHANGES_MAX + 4));
        store.mark_undone(&["c10".into()]).unwrap();
        assert!(store.changes().iter().any(|c| c.id == "c10" && c.undone));
    }

    /// A read is marked at most once an hour per file, apart from the
    /// file: its author, times and the change log stay as they were.
    #[test]
    fn reads_are_marked_hourly_and_change_nothing_else() {
        const HOUR: i64 = 3_600_000;
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        store.put("/a.md", "a", &author(), 5).unwrap();
        store.put("/b.md", "b", &author(), 6).unwrap();
        store.commit();
        let before = store.file("/a.md").unwrap();
        assert_eq!(before.last_read_at, None);
        let paths = ["/a.md".to_string(), "/b.md".into(), "/gone.md".into()];
        assert_eq!(store.mark_read(&paths, 10 * HOUR, HOUR).unwrap(), 2);
        store.commit();
        let read = store.file("/a.md").unwrap();
        assert_eq!(read.last_read_at, Some(10 * HOUR));
        assert_eq!(
            (read.updated_at, read.created_at, read.author, read.text),
            (
                before.updated_at,
                before.created_at,
                before.author,
                before.text
            )
        );
        assert!(store.changes().is_empty(), "a read is not a change");
        assert!(store.file("/gone.md").is_none(), "no file made by a read");
        // Within the hour: nothing written, not even a new version.
        let version = version_hex(&doc);
        assert_eq!(store.mark_read(&paths, 11 * HOUR - 1, HOUR).unwrap(), 0);
        store.commit();
        assert_eq!(version_hex(&doc), version);
        // After it, marked again.
        assert_eq!(store.mark_read(&paths[..1], 11 * HOUR, HOUR).unwrap(), 1);
        assert_eq!(store.file("/a.md").unwrap().last_read_at, Some(11 * HOUR));
        // A write keeps the mark; a delete drops it, so a file made again
        // at the path starts unread.
        store.put("/a.md", "a2", &author(), 12 * HOUR).unwrap();
        assert_eq!(store.file("/a.md").unwrap().last_read_at, Some(11 * HOUR));
        store.remove("/a.md").unwrap();
        store.put("/a.md", "new", &author(), 13 * HOUR).unwrap();
        assert_eq!(store.file("/a.md").unwrap().last_read_at, None);
    }

    fn entry(
        id: &str,
        at: i64,
        author: MemoryAuthor,
        path: &str,
        action: MemoryAction,
    ) -> MemoryChange {
        MemoryChange {
            id: id.into(),
            at,
            author,
            path: path.into(),
            action,
            summary: "Added 1 line".into(),
            before: None,
            owner_text: false,
            undo: Some(format!("v{id}")),
            undone: false,
            untrusted: None,
            archive: None,
        }
    }

    /// Edits by one author to one file in a row fold into the first, which
    /// keeps its undo version; another author's edit between, an undone
    /// entry, an undo or a move to the archive never fold.
    #[test]
    fn the_log_folds_runs_of_one_authors_edits_to_a_file() {
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        let session = |chat: &str| MemoryAuthor::Session {
            chat_id: chat.into(),
            title: None,
        };
        let edit = MemoryAction::Edit;
        let mut log = vec![
            entry("a1", 1, session("s1"), "/a.md", MemoryAction::Create),
            entry("b1", 2, session("s1"), "/b.md", MemoryAction::Create),
            entry("a2", 3, session("s1"), "/a.md", edit.clone()),
            entry("a3", 4, session("s1"), "/a.md", edit.clone()),
            // Someone else edits b between: b's runs stay apart.
            entry("b2", 5, MemoryAuthor::Owner, "/b.md", edit.clone()),
            entry("b3", 6, session("s1"), "/b.md", edit.clone()),
            entry("c1", 7, session("s1"), "/c.md", MemoryAction::Create),
            entry("c2", 8, session("s1"), "/c.md", edit.clone()),
            entry("d1", 9, session("s1"), "/d.md", MemoryAction::Delete),
        ];
        log[7].undone = true;
        let mut moved = entry("e1", 10, session("s1"), "/e.md", MemoryAction::Delete);
        moved.archive = Some("x".into());
        log.push(moved);
        log.push(entry("e2", 11, session("s1"), "/e.md", edit.clone()));
        for change in &log {
            store.log(change).unwrap();
        }
        assert_eq!(store.fold_log().unwrap(), 2);
        store.commit();
        let ids: Vec<String> = store.changes().into_iter().rev().map(|c| c.id).collect();
        assert_eq!(ids, ["a1", "b1", "b2", "b3", "c1", "c2", "d1", "e1", "e2"]);
        let a = store.changes().into_iter().find(|c| c.id == "a1").unwrap();
        assert_eq!(a.summary, "Added 1 line (+2 more edits)");
        assert_eq!((a.at, a.undo.as_deref()), (4, Some("va1")));
        // Nothing left to fold; a later edit folds into the folded entry.
        assert_eq!(store.fold_log().unwrap(), 0);
        store
            .log(&entry("a4", 12, session("s1"), "/a.md", edit))
            .unwrap();
        assert_eq!(store.fold_log().unwrap(), 1);
        let a = store.changes().into_iter().find(|c| c.id == "a1").unwrap();
        assert_eq!(a.summary, "Added 1 line (+3 more edits)");
    }

    /// A note written as it is keeps its author, times and read mark, and
    /// says when and by which pass it was archived.
    #[test]
    fn a_file_moves_with_its_metadata() {
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        let file = MemoryFile {
            path: "/old.md".into(),
            text: "old".into(),
            author: MemoryAuthor::Notebook,
            created_at: 3,
            updated_at: 4,
            last_read_at: Some(5),
            archived_at: None,
        };
        store.put_file(&file, Some((9, "p1"))).unwrap();
        let moved = store.file("/old.md").unwrap();
        assert_eq!(moved.archived_at, Some(9));
        assert_eq!(store.archived_by("/old.md").as_deref(), Some("p1"));
        assert_eq!(
            MemoryFile {
                archived_at: None,
                ..moved
            },
            file
        );
        store
            .put_file(
                &MemoryFile {
                    last_read_at: None,
                    ..file
                },
                None,
            )
            .unwrap();
        let back = store.file("/old.md").unwrap();
        assert_eq!((back.last_read_at, back.archived_at), (None, None));
    }

    #[test]
    fn an_old_version_reads_back() {
        let doc = LoroDoc::new();
        let store = StoreDoc::new(&doc);
        store.put(MEMORY_INDEX, "v1", &author(), 1).unwrap();
        store.commit();
        let before = version_hex(&doc);
        store.put(MEMORY_INDEX, "v2", &author(), 2).unwrap();
        store.put("/new.md", "n", &author(), 2).unwrap();
        store.commit();
        let old = store.files_at(&before).unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].text, "v1");
        assert_eq!(unhex(&hex(&[0, 255, 16])).unwrap(), vec![0, 255, 16]);
    }
}
