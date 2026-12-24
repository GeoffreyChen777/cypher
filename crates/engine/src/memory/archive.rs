//! Making room (docs/design/memory-reclaim.md): what a pass does, in a fixed
//! order, when a store is over its target (`MEMORY_STORE_TARGET`,
//! `MEMORY_FILES_TARGET`).
//!
//! 1. **Fold the change log** ([`StoreDoc::fold_log`]): free, no model.
//! 2. **Move cold notes to the store's archive**: a note `MEMORY.md` doesn't
//!    link or mention, that no run read or changed for two months
//!    ([`p::MEMORY_COLD_AFTER_MS`]), oldest first, until the store is under
//!    its target. Deterministic, no model, so it works with no runtime at
//!    all. The archive is a doc of its own ([`p::MemoryScope::archive_id`]):
//!    same relative paths, never in a prompt, not counted toward the target,
//!    read by `memory view`/`search` under `/archive/<root>`, written only
//!    here. Nothing is deleted.
//! 3. **Only if still over**, a model pass rewrites the oldest topic files
//!    to a byte budget ([`RewritePlan`]): the one lossy step, bounded and
//!    explicit, and still held to the target like any pass.
//!
//! Every move is logged in the store (a `delete` carrying the archive's
//! version before it), so Undo of the pass, or of the one change, takes the
//! note back out of the archive exactly as it was.

use cypher_proto::{
    self as p, MEMORY_FILES_TARGET, MEMORY_INDEX, MEMORY_STORE_TARGET, MemoryAction, MemoryAuthor,
    MemoryChange, MemoryFile, MemoryScope, MemoryStore, ReclaimReport,
};

use super::Memory;
use super::doc::{self, StoreDoc};
use crate::EngineError;
use crate::util::new_id;

/// Topic files a rewrite (③) is given at most.
const REWRITE_FILES_MAX: usize = 20;
/// What ③ aims below the target, so the next small write doesn't cross it
/// again at once.
const REWRITE_MARGIN: usize = 4 * 1024;
/// The summary of a move in the store's log.
pub(super) const MOVED: &str = "Moved to the archive";

/// When a run last used `file`: read it, changed it or made it.
pub(super) fn last_touch(file: &MemoryFile) -> i64 {
    file.last_read_at
        .unwrap_or(0)
        .max(file.updated_at)
        .max(file.created_at)
}

/// Whether `index` (the text of `MEMORY.md`) links or mentions the file at
/// store path `path` in any form: `/decisions/rounding.md`,
/// `decisions/rounding.md`, `/project/decisions/rounding.md`,
/// `[x](decisions/rounding.md)`, `decisions/rounding` or, for a file in a
/// folder, its name `rounding.md`. Case-insensitive; on doubt it counts as
/// linked, so a note the index points to is never archived.
pub(super) fn linked(index: &str, path: &str) -> bool {
    let index = index.to_lowercase();
    let rel = path.trim_start_matches('/').to_lowercase();
    if rel.is_empty() {
        return false;
    }
    let mut forms = vec![rel.clone()];
    let stem = rel.strip_suffix(".md").unwrap_or(&rel);
    if stem.contains('/') {
        forms.push(stem.to_string());
    }
    if let Some((_, name)) = rel.rsplit_once('/') {
        forms.push(name.to_string());
    }
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    forms.iter().any(|form| {
        index.match_indices(form.as_str()).any(|(at, _)| {
            let before = index[..at].chars().next_back();
            let after = index[at + form.len()..].chars().next();
            before.is_none_or(|c| !(word(c) || c == '.'))
                && after.is_none_or(|c| !(word(c) || (c == '/' && !form.ends_with(".md"))))
        })
    })
}

/// The notes ② moves, in order: cold, not linked from `MEMORY.md`, never
/// `MEMORY.md`, oldest first, until the store would be under its target
/// (bytes and files). Empty when it is under already.
pub(super) fn demotions(files: &[MemoryFile], now: i64) -> Vec<&MemoryFile> {
    let mut bytes: usize = files.iter().map(|f| f.text.len()).sum();
    let mut count = files.len();
    let under =
        |bytes: usize, count: usize| bytes <= MEMORY_STORE_TARGET && count <= MEMORY_FILES_TARGET;
    if under(bytes, count) {
        return Vec::new();
    }
    let index = files
        .iter()
        .find(|f| f.path == MEMORY_INDEX)
        .map(|f| f.text.as_str())
        .unwrap_or_default();
    let mut cold: Vec<&MemoryFile> = files
        .iter()
        .filter(|f| f.path != MEMORY_INDEX)
        .filter(|f| now - last_touch(f) >= p::MEMORY_COLD_AFTER_MS)
        .filter(|f| !linked(index, &f.path))
        .collect();
    cold.sort_by(|a, b| last_touch(a).cmp(&last_touch(b)).then(a.path.cmp(&b.path)));
    let mut out = Vec::new();
    for file in cold {
        if under(bytes, count) {
            break;
        }
        bytes -= file.text.len();
        count -= 1;
        out.push(file);
    }
    out
}

/// What ③ asks of a model: the oldest topic files, how big they are now
/// and how big they may be after.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RewritePlan {
    /// Store paths, oldest first, with their size and last use.
    pub files: Vec<(String, usize, i64)>,
    /// Their size together now, and at most after.
    pub total: usize,
    pub budget: usize,
    /// Files the store must lose (merged into others) to be under its
    /// file target.
    pub merge: usize,
}

/// The rewrite ③ asks for when the store is still over its target: the
/// oldest topic files (never `MEMORY.md`) until they hold twice what must
/// go, at most [`REWRITE_FILES_MAX`]; they may keep at most what leaves the
/// store [`REWRITE_MARGIN`] under its target, but never less than half
/// their size (a rewrite, not a wipe). `None` when under.
pub(super) fn rewrite_plan(files: &[MemoryFile]) -> Option<RewritePlan> {
    let bytes: usize = files.iter().map(|f| f.text.len()).sum();
    let merge = files.len().saturating_sub(MEMORY_FILES_TARGET);
    if bytes <= MEMORY_STORE_TARGET && merge == 0 {
        return None;
    }
    let need = (bytes + REWRITE_MARGIN).saturating_sub(MEMORY_STORE_TARGET);
    let mut topics: Vec<&MemoryFile> = files
        .iter()
        .filter(|f| f.path != MEMORY_INDEX && !f.text.is_empty())
        .collect();
    topics.sort_by(|a, b| last_touch(a).cmp(&last_touch(b)).then(a.path.cmp(&b.path)));
    let mut chosen = Vec::new();
    let mut total = 0;
    for file in topics {
        if chosen.len() >= REWRITE_FILES_MAX || (total >= need * 2 && chosen.len() > merge) {
            break;
        }
        total += file.text.len();
        chosen.push((file.path.clone(), file.text.len(), last_touch(file)));
    }
    if chosen.is_empty() {
        return None;
    }
    let budget = total.saturating_sub(need).max(total / 2);
    Some(RewritePlan {
        files: chosen,
        total,
        budget,
        merge,
    })
}

/// The system prompt of ③ over `title` at `root`: shorten the listed
/// files, nothing else.
pub(super) fn rewrite_prompt(title: &str, root: &str) -> String {
    format!(
        "You are making room in {title}, kept at {root}: markdown files that agents read at the \
start of every session. It is over its size target. Notes nobody used for two months were \
already moved to its archive; what is left is still in use, so this is the last resort. \
Nobody is watching this run, and you cannot ask anything.

Do exactly this, with the memory tool:
1. Read each file the request lists (`memory view`), and nothing else.
2. Rewrite each one in place, shorter, so that together they fit the request's byte budget. \
Keep decisions and their reasons, the user's preferences, pitfalls and how to avoid them, \
commands and facts someone will need again. Drop narrative: what happened in which session, \
history that no longer matters, repetition, examples beyond the first.
3. Don't touch any other file, don't create files, and don't delete a listed file unless you \
merged it into another listed file (the request says when files must be merged).
4. Never add anything new, and never save secrets (keys, tokens, passwords).

Finish with one sentence: which files you shortened."
    )
}

/// The request ③ starts with. Starts "Make room in the memory now." like
/// any reclaim's.
pub(super) fn rewrite_request(
    row: &MemoryStore,
    root: &str,
    plan: &RewritePlan,
    report: &ReclaimReport,
) -> String {
    let kb = |bytes: usize| bytes.div_ceil(1024);
    let mut out = vec![
        "Make room in the memory now.".to_string(),
        format!(
            "It holds {} KB in {} files and must end under {} KB and {} files.",
            kb(row.bytes as usize),
            row.files,
            MEMORY_STORE_TARGET / 1024,
            MEMORY_FILES_TARGET
        ),
    ];
    if report.archived > 0 {
        out.push(format!(
            "Moving {} unused notes to the archive freed {} KB; it is still over.",
            report.archived,
            kb(report.archived_bytes as usize)
        ));
    }
    out.push(format!(
        "Shorten these files, the least recently used first ({} KB together now; make them at \
         most {} KB together):",
        kb(plan.total),
        plan.budget / 1024
    ));
    for (path, size, touched) in &plan.files {
        let day = chrono::DateTime::from_timestamp_millis(*touched)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        out.push(format!(
            "- {root}{path} · {} KB · last used {day}",
            kb(*size)
        ));
    }
    if plan.merge > 0 {
        out.push(format!(
            "It also has {} files too many: merge listed files into others in the list so there \
             are at least {} fewer.",
            plan.merge, plan.merge
        ));
    }
    out.join("\n")
}

/// The text a note gets in the archive when an older copy of the same path
/// is there already: the new one first, then the old, so nothing is lost.
fn combined(new: &str, old: &MemoryFile) -> String {
    let day = chrono::DateTime::from_timestamp_millis(old.archived_at.unwrap_or(old.updated_at))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    format!(
        "{}\n\n---\n\n_Archived earlier ({day}):_\n\n{}",
        new.trim_end(),
        old.text
    )
}

impl Memory {
    /// The archive doc's id for `scope`'s store.
    pub(super) fn archive_id(&self, scope: &MemoryScope) -> String {
        scope.archive_id(&self.inner.user_key)
    }

    /// Steps ① and ② of making room in `scope`'s store, as pass `pass_id`,
    /// judging coldness at `now` (ms): what they did. ① always; ② only
    /// while the store is over its target.
    pub(super) async fn make_room(
        &self,
        scope: &MemoryScope,
        pass_id: &str,
        now: i64,
    ) -> Result<ReclaimReport, EngineError> {
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let handle = self.open_for_write(scope, &store_id).await?;
        let store = StoreDoc::new(handle.doc().doc());
        let mut report = ReclaimReport {
            folded: store.fold_log()? as u32,
            ..Default::default()
        };
        if report.folded > 0 {
            store.commit();
        }
        let files = store.files_list();
        let moving: Vec<MemoryFile> = demotions(&files, now).into_iter().cloned().collect();
        if moving.is_empty() {
            self.inner.doc_host.flush_chat_sync(&store_id);
            return Ok(report);
        }
        // Into the archive first, committed and on its way: a crash before
        // the store lets go of them leaves a copy in both, never in none.
        let archive_id = self.archive_id(scope);
        let archive_guard = self.store_lock(&archive_id);
        let _archive_held = archive_guard.lock().await;
        let archive_handle = self.open_for_write(scope, &archive_id).await?;
        let archive = StoreDoc::new(archive_handle.doc().doc());
        let archive_undo = doc::version_hex(archive.raw());
        let moved_at = p::now_ms();
        for file in &moving {
            let text = match archive.file(&file.path) {
                Some(old) if !old.text.is_empty() && old.text != file.text => {
                    combined(&file.text, &old)
                }
                _ => file.text.clone(),
            };
            let copy = MemoryFile {
                text,
                archived_at: None,
                ..file.clone()
            };
            archive.put_file(&copy, Some((moved_at, pass_id)))?;
        }
        archive.commit();
        self.inner.doc_host.flush_chat_sync(&archive_id);
        let author = MemoryAuthor::Consolidation {
            pass_id: pass_id.to_string(),
        };
        for file in &moving {
            let version = doc::version_hex(store.raw());
            store.remove(&file.path)?;
            store.log(&MemoryChange {
                id: new_id(),
                at: moved_at,
                author: author.clone(),
                path: file.path.clone(),
                action: MemoryAction::Delete,
                summary: MOVED.into(),
                before: Some(p::clip(&file.text, 4_000)),
                owner_text: false,
                undo: Some(version),
                undone: false,
                untrusted: None,
                archive: Some(archive_undo.clone()),
            })?;
        }
        store.commit();
        self.sync_row(scope, &store_id, &store);
        self.inner.doc_host.flush_chat_sync(&store_id);
        self.sync_archive_row(scope, &archive);
        report.archived = moving.len() as u32;
        report.archived_bytes = moving.iter().map(|f| f.text.len() as u64).sum();
        report.archive_undo = Some(archive_undo);
        tracing::info!(store = %store_id, archived = report.archived,
            bytes = report.archived_bytes, folded = report.folded, "memory: cold notes archived");
        Ok(report)
    }

    /// Development and tests: put one note into `scope`'s archive as a
    /// reclaim moves it there (stamped archived by `pass_id`), without the
    /// reclaim's choice of notes or the store's side of the move.
    #[doc(hidden)]
    pub async fn seed_archive_file(
        &self,
        scope: &MemoryScope,
        path: &str,
        text: &str,
        pass_id: &str,
    ) -> Result<(), EngineError> {
        let path = super::tool::normalize_file(path)?;
        let archive_id = self.archive_id(scope);
        let guard = self.store_lock(&archive_id);
        let _held = guard.lock().await;
        let handle = self.open_for_write(scope, &archive_id).await?;
        let archive = StoreDoc::new(handle.doc().doc());
        let at = p::now_ms();
        archive.put_file(
            &MemoryFile {
                path,
                text: text.to_string(),
                author: MemoryAuthor::Owner,
                created_at: at,
                updated_at: at,
                last_read_at: None,
                archived_at: None,
            },
            Some((at, pass_id)),
        )?;
        archive.commit();
        self.inner.doc_host.flush_chat_sync(&archive_id);
        self.sync_archive_row(scope, &archive);
        Ok(())
    }

    /// Rewrite the row's archive counts from the archive doc.
    pub(super) fn sync_archive_row(&self, scope: &MemoryScope, archive: &StoreDoc) {
        let files = archive.files_list();
        let Ok(mut row) = self.ensure_row(scope) else {
            return;
        };
        row.archive_files = files.len() as u32;
        row.archive_bytes = files.iter().map(|f| f.text.len() as u64).sum();
        if let Err(err) = self.put_row_fields(&row, &["archiveFiles", "archiveBytes"]) {
            tracing::warn!(store = %row.id, error = %err, "memory archive counts not written");
        }
    }

    /// The archive's files, for the app's view: none opened for a store
    /// whose row says it has no archive.
    pub(super) fn archive_files(
        &self,
        scope: &MemoryScope,
        row: &MemoryStore,
    ) -> Result<Vec<MemoryFile>, EngineError> {
        if row.archive_files == 0 {
            return Ok(Vec::new());
        }
        let Some(handle) = self.open_owned(&row.id, &self.archive_id(scope))? else {
            return Ok(Vec::new());
        };
        Ok(StoreDoc::new(handle.doc().doc()).files_list())
    }

    /// Take the notes pass `pass_id` archived back into `store` (whose lock
    /// the caller holds), exactly as they were, and the archive back to
    /// `archive_undo`. A note made again in the store since stays archived
    /// (nothing is overwritten): those paths are returned second.
    pub(super) async fn take_back(
        &self,
        scope: &MemoryScope,
        store: &StoreDoc<'_>,
        store_undo: &str,
        pass_id: &str,
        archive_undo: &str,
    ) -> Result<(usize, Vec<String>), EngineError> {
        let archive_id = self.archive_id(scope);
        let guard = self.store_lock(&archive_id);
        let _held = guard.lock().await;
        let handle = self.open_for_write(scope, &archive_id).await?;
        let archive = StoreDoc::new(handle.doc().doc());
        let mut back = Vec::new();
        let mut kept = Vec::new();
        for file in archive.files_list() {
            if archive.archived_by(&file.path).as_deref() != Some(pass_id) {
                continue;
            }
            let made_again = store.file(&file.path).is_some_and(|now| {
                !matches!(&now.author, MemoryAuthor::Consolidation { pass_id: id } if id == pass_id)
            });
            if made_again {
                kept.push(file.path);
            } else {
                back.push(file.path);
            }
        }
        if back.is_empty() {
            return Ok((0, kept));
        }
        store.restore_at(store_undo, &back)?;
        archive.restore_at(archive_undo, &back)?;
        archive.commit();
        self.inner.doc_host.flush_chat_sync(&archive_id);
        self.sync_archive_row(scope, &archive);
        Ok((back.len(), kept))
    }

    /// Undo one move to the archive (change `change`): the note back into
    /// `store` as it was, and out of the archive.
    pub(super) async fn take_back_one(
        &self,
        scope: &MemoryScope,
        store: &StoreDoc<'_>,
        change: &MemoryChange,
    ) -> Result<(), EngineError> {
        let (Some(store_undo), Some(archive_undo)) = (&change.undo, &change.archive) else {
            return Err(EngineError::Other("That change can't be undone.".into()));
        };
        if store.file(&change.path).is_some() {
            return Err(EngineError::Other(format!(
                "{} is in memory again; the archived copy stays in the archive.",
                change.path.trim_start_matches('/')
            )));
        }
        let archive_id = self.archive_id(scope);
        let guard = self.store_lock(&archive_id);
        let _held = guard.lock().await;
        let handle = self.open_for_write(scope, &archive_id).await?;
        let archive = StoreDoc::new(handle.doc().doc());
        let paths = [change.path.clone()];
        store.restore_at(store_undo, &paths)?;
        archive.restore_at(archive_undo, &paths)?;
        archive.commit();
        self.inner.doc_host.flush_chat_sync(&archive_id);
        self.sync_archive_row(scope, &archive);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 3_600_000;
    const KB: usize = 1024;

    fn file(path: &str, size: usize, touched: i64) -> MemoryFile {
        MemoryFile {
            path: path.into(),
            text: "x".repeat(size),
            author: MemoryAuthor::Owner,
            created_at: touched,
            updated_at: touched,
            last_read_at: None,
            archived_at: None,
        }
    }

    #[test]
    fn any_mention_of_a_path_in_the_index_links_it() {
        let index = "- Build: see `build-and-test.md`\n- [Rounding](decisions/rounding.md)\n\
                     - Deploys: /project/ops/deploy.md\n- Billing notes in billing/invoices\n\
                     - Style.md is old\n";
        for path in [
            "/build-and-test.md",
            "/decisions/rounding.md",
            "/ops/deploy.md",
            "/billing/invoices.md",
            "/style.md",
        ] {
            assert!(linked(index, path), "{path}");
        }
        // A nested file's name alone counts too (an index that links
        // `rounding.md` loosely still keeps it).
        assert!(linked("- see rounding.md", "/decisions/rounding.md"));
        for path in [
            "/test.md",
            "/and-test.md",
            "/decisions.md",
            "/ops/deploy-old.md",
            "/rounding-2.md",
        ] {
            assert!(!linked(index, path), "{path}");
        }
        assert!(!linked("", "/a.md"));
    }

    /// ② moves cold notes, oldest first, never MEMORY.md, a linked note or
    /// a recently read one, and stops once the store is under its target.
    #[test]
    fn cold_unlinked_notes_go_oldest_first_until_under() {
        let now = 1_000 * DAY;
        let old = now - 61 * DAY;
        let mut index = file(MEMORY_INDEX, 2 * KB, now - 400 * DAY);
        index.text = format!("- see linked.md\n{}", "x".repeat(2 * KB));
        let mut read = file("/read.md", 60 * KB, old - 50 * DAY);
        read.last_read_at = Some(now - 59 * DAY);
        let files = vec![
            index,
            file("/linked.md", 60 * KB, old - 100 * DAY),
            read,
            file("/fresh.md", 60 * KB, now - DAY),
            file("/cold-1.md", 60 * KB, old - 30 * DAY),
            file("/cold-2.md", 60 * KB, old - 20 * DAY),
            file("/cold-3.md", 60 * KB, old - 10 * DAY),
            file("/cold-4.md", 60 * KB, old),
            file("/warm-1.md", 60 * KB, now - 10 * DAY),
            file("/warm-2.md", 60 * KB, now - 10 * DAY),
        ];
        // 9 × 60 KB + the index ≈ 542 KB: one 60 KB note brings it under.
        let moved: Vec<&str> = demotions(&files, now)
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(moved, ["/cold-1.md"]);
        // More over: more go, still oldest first, never the others.
        let mut more = files.clone();
        more.extend((0..3).map(|n| file(&format!("/warm-x{n}.md"), 60 * KB, now)));
        let moved: Vec<&str> = demotions(&more, now)
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(
            moved,
            ["/cold-1.md", "/cold-2.md", "/cold-3.md", "/cold-4.md"]
        );
        // Under the target: nothing moves, however cold.
        assert!(demotions(&files[..5], now).is_empty());
        // Too many files counts as over too.
        let many: Vec<MemoryFile> = (0..=MEMORY_FILES_TARGET)
            .map(|n| file(&format!("/n{n:03}.md"), 10, old - n as i64))
            .collect();
        let moved = demotions(&many, now);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].path, format!("/n{:03}.md", MEMORY_FILES_TARGET));
    }

    /// ③ gets the oldest topic files until they hold twice what must go,
    /// and may at most halve them; nothing when under.
    #[test]
    fn a_rewrite_is_bounded_and_oldest_first() {
        let now = 1_000 * DAY;
        let mut files = vec![file(MEMORY_INDEX, 30 * KB, 0)];
        files.extend((0..9).map(|n| file(&format!("/t{n}.md"), 60 * KB, now - (n as i64) * DAY)));
        // 570 KB: 58 KB + the 4 KB margin must go; the files listed hold
        // at least twice that.
        let plan = rewrite_plan(&files).unwrap();
        let paths: Vec<&str> = plan.files.iter().map(|(p, _, _)| p.as_str()).collect();
        assert_eq!(paths, ["/t8.md", "/t7.md", "/t6.md"]);
        assert_eq!(plan.total, 180 * KB);
        assert_eq!(plan.budget, 180 * KB - 62 * KB);
        assert_eq!(plan.merge, 0);
        // Never asked to keep less than half of what it is given.
        let mut few = vec![file(MEMORY_INDEX, 64 * KB, 0)];
        few.extend((0..9).map(|n| file(&format!("/b{n}.md"), 63 * KB, n as i64)));
        few[1].text = "x".repeat(2 * KB);
        let plan = rewrite_plan(&few[..]).unwrap();
        assert!(plan.budget >= plan.total / 2, "{plan:?}");
        // Over by files only: enough files to merge, at their size.
        let many: Vec<MemoryFile> = (0..=MEMORY_FILES_TARGET)
            .map(|n| file(&format!("/n{n:03}.md"), 10, n as i64))
            .collect();
        let plan = rewrite_plan(&many).unwrap();
        assert_eq!((plan.files.len(), plan.merge, plan.budget), (2, 1, 20));
        assert!(rewrite_plan(&files[..5]).is_none());
        let row = MemoryStore {
            bytes: 570 * KB as u64,
            files: 10,
            ..MemoryStore::new("m".into(), MemoryScope::You, "d".into(), 0)
        };
        let plan = rewrite_plan(&files).unwrap();
        let text = rewrite_request(
            &row,
            "/project",
            &plan,
            &ReclaimReport {
                archived: 2,
                archived_bytes: 30 * KB as u64,
                ..Default::default()
            },
        );
        assert!(text.starts_with("Make room in the memory now.\nIt holds 570 KB in 10 files"));
        assert!(text.contains("Moving 2 unused notes to the archive freed 30 KB"));
        assert!(text.contains("(180 KB together now; make them at most 118 KB together)"));
        assert!(text.contains("\n- /project/t8.md · 60 KB · last used "));
        let prompt = rewrite_prompt("the memory of the project “api”", "/project");
        assert!(prompt.contains("Keep decisions") && prompt.contains("Drop narrative"));
        assert!(prompt.contains("Don't touch any other file"));
    }
}
