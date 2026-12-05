# Memory reclaim

Status: **built** on `cypher/memory-reclaim` (2026-12-05, three steps), not released. How a
memory store ([Memory](memory.md)) stays under its size target without a run someone waits
on ever doing housekeeping, and why the nightly passes had been failing.

## 1. The problem

A memory store's files are kept under 512 KB and 200 files. Until this change the limit was a
wall: a write that would cross it returned an error to the run making it, in the user's live
chat ("remove what is stale first"), and the agent then spent turns deleting and merging
notes while the user waited. The nightly consolidation pass, the one thing meant to keep a
store tidy, had meanwhile been failing on the owner's machine for days (§9), so stores grew
until they hit the wall.

## 2. The owner's rule and decisions

- **A run a user is waiting on never does housekeeping.** Its write is saved; making room is
  a background job.
- **D1** Cold notes are **moved** to an archive, never deleted. Lossy compression (a model
  rewriting notes shorter) is the last resort.
- **D2** The hot store's limit **stays 512 KB**: the archive takes the pressure.
- **D3** Making room runs **at once** when the target is crossed, not at the nightly hour.

## 3. Target and reserve

| | Target | Reserve above it | Who may use the reserve |
|---|---|---|---|
| Bytes (all files of a store) | 512 KB (`MEMORY_STORE_TARGET`) | 64 KB (`MEMORY_STORE_RESERVE`) | Runs someone waits on: sessions, workspace threads, the owner in the app |
| Files | 200 (`MEMORY_FILES_TARGET`) | 20 (`MEMORY_FILES_RESERVE`) | the same |
| One file | 64 KB (`MEMORY_FILE_MAX`) | none | nobody |

Decided in one place, `check_limits(store, planned, Room)` (`crates/engine/src/memory.rs`):
a background pass (`MemoryAuthor::Consolidation`, i.e. a pass chat) gets `Room::Target`,
everyone else `Room::Reserve`. A write that doesn't make the store bigger or add a file
always fits, so a store over its target can always be edited down.

- **Under the target**: saved.
- **Crossing the target, within the reserve**: saved; the tool's answer carries one quiet
  line ("Memory is now 514 KB, over its 512 KB target; a background pass will tidy it.
  Nothing to do here: carry on and keep saving as usual."), and a reclaim is asked for.
- **Past the reserve**: refused, saying a tidy-up has been asked for and to save again later
  (never "delete or merge notes"), and a reclaim is asked for.

The archive (§6) is not counted toward any of these.

## 4. The request and its scheduling

A write over the target sets the store row's `reclaimRequestedAt` (one outstanding at a
time: a burst of writes asks once). The pass host (`crates/engine/src/memory/passes.rs`,
`tend`) starts a **reclaim pass** (`MemoryPass.reclaim`) at once (`reclaim_due`): whatever
the hour, and whether consolidation is on or off, because it is capacity housekeeping, not
consolidation. Rules:

- never beside a running pass; at most one reclaim an hour (`RECLAIM_GAP_MS`), so a store a
  reclaim couldn't shrink doesn't start one per write;
- a request the store no longer needs (someone made room) is dropped;
- a failed reclaim is retried like any failed pass (15 min, 1 h, then nightly) while the
  store is still over;
- a reclaim reads no conversations: the next consolidation still reads from where the last
  one did, and the nightly pass still runs that night (`window_start`, `nightly_gap_passed`);
- "Run now" or the nightly pass, when due, answers a pending request instead; it runs the
  same model-free steps first (§7) when the store is over.

## 5. When a note was last used (`lastReadAt`)

Coldness needs reads, not only writes. A run's `memory view` of a file, or a `memory search`
that returns it, marks the file read in the store doc's root map `memoryReads` (path → ms):
at most once an hour per file, one commit per store per call, no log entry, no new
`updatedAt`, no pass trigger, never in the prompt (`MemoryFile.lastReadAt`). It is a root map
of its own rather than a field of the file's metadata, so a read on one device never races a
write's author and times on another. Passes' reads don't count (they read everything), and
neither do reads of the archive.

A note's **last use** is the latest of `lastReadAt`, `updatedAt` and `createdAt`
(`archive::last_touch`).

## 6. The archive

One archive per store, a Loro doc of its own beside the store's: id
`MemoryScope::archive_id` = the store id + `-archive` (`mem-p-<space>-archive`…), synced
through its own chat2 room exactly like the store (the Edge's ChatRoom is a generic log relay
keyed by id, so nothing there changed). It uses the store doc's schema (`memoryFiles`,
`mem:<path>`, `memoryReads`); each note keeps the metadata it had in the store (author,
times, read mark) plus `archivedAt` and `archivedBy` (the pass).

- **Never injected.** `prompt_roots` skips archive roots. A run whose stores have an archive
  gets one line saying where it is ("Notes unused for two months are moved to
  /archive/project (read-only, not shown here); `memory search` still finds them").
- **Not counted** toward the target: the row's `files`/`bytes` are the store's; the archive
  has its own `archiveFiles`/`archiveBytes`.
- **Reachable** by `memory view` and `memory search` as one more root per store,
  `/archive<root>`: `/archive/you`, `/archive/project`, `/archive/workspace`, `/archive/role`,
  `/archive/projects/<name>`. A demoted note keeps its relative path, so
  `/project/decisions/rounding.md` is found at `/archive/project/decisions/rounding.md`.
  `memory view /archive` lists the archives. A root appears only when the row says the
  archive holds something, so a store that never archived opens no archive doc or room.
- **Read-only for every writer** (sessions, workspaces, passes, the owner's edits). Only the
  engine's reclaim step writes it; a write there is refused with "…is the archive of
  /project: notes moved out after two months unused. It is read-only; to use a note again,
  save what still holds in /project."
- **Nothing is lost.** A note is written to the archive and committed before the store lets
  go of it (a crash leaves a copy in both, never in none). A path archived again keeps its
  earlier archived text below the new one ("Archived earlier (date)").

Shipped clients ignore it: the new row fields, `MemoryView.archive`, `MemoryFile.archivedAt`
and `MemoryChange.archive` are all optional on the wire; iOS decodes with explicit keys and
skips them; a move to the archive is logged with the existing `delete` action, so an older
app shows "old.md · Moved to the archive".

## 7. The fixed order

Steps ① and ② are deterministic Rust (`crates/engine/src/memory/archive.rs`,
`Memory::make_room`), run when a pass starts on a store over its target (always for a
reclaim). They need no model, so they work with no runtime installed.

1. **Fold the change log** (`StoreDoc::fold_log`). An edit by the same author to the same
   file as the entry before it on that file joins that entry, which keeps its id, its text
   before and its undo version (so Undo still puts the file back as it was before both) and
   takes the later time: "Added 2 lines (+3 more edits)". Undone entries, undos and archive
   moves never fold. The log is not counted toward the target, so this frees log room (the
   log keeps 300 entries, `MEMORY_CHANGES_MAX`), never target bytes.
2. **Move cold notes to the archive** (`archive::demotions`): notes that
   - are not `MEMORY.md`,
   - are not linked or mentioned by `MEMORY.md` in any form (`/decisions/rounding.md`,
     `decisions/rounding.md`, `/project/decisions/rounding.md`, a Markdown link,
     `decisions/rounding`, or a nested file's name `rounding.md`; case-insensitive, and on
     doubt it counts as linked: `archive::linked`),
   - and were last used 60 days ago or more (`MEMORY_COLD_AFTER_MS`),

   oldest last use first, until the store is under its target in bytes and files; then it
   stops. Each move is logged in the store (§8).
3. **Only if still over**, a model shortens the oldest topic files (`archive::rewrite_plan`):
   the least recently used topic files (never `MEMORY.md`) until they hold twice what must go,
   at most 20; they may keep at most what leaves the store 4 KB under its target, but never
   less than half their size. The pass's system prompt (`archive::rewrite_prompt`) says to
   read and rewrite only those files, keep decisions, preferences, pitfalls and what someone
   will need again, drop narrative, touch nothing else, add nothing; its request names the
   files, their sizes and last use, and the byte budget. It runs on the existing pass
   machinery (hidden pass chat, memory tools only, the newest writer's runtime and model) and
   still has the hard target: a pass may not take the store over it.

A reclaim that ① and ② bring under its target ends there: done, no model, no pass chat, no
tokens. A consolidation (Run now, nightly) on a store over its target runs ① and ② first, then
its usual model run, told to end under the target if it is still over.

Each step reports what it did on the pass row (`MemoryPass.reclaimed`, `ReclaimReport`):
`folded`; `archived`, `archivedBytes`; `rewrite`, `rewritten`, `rewrittenBytes` (measured when
the pass ends: the files the model changed, their size before the pass against now). The
pass's summary leads with the same in words: "Archived 3 notes, freed 48 KB. Rewrote 2 files
shorter, freed 12 KB." followed by the model's sentence, if any.

## 8. Undo

A pass stays undoable as a whole, as before (Settings › Memory, "Undo this pass", the latest
pass only, once it has ended):

- what the model changed goes back to the store's version before the pass (only the files the
  pass changed: a session's write that landed while it ran stays);
- every note the pass archived (found by the archive's own `archivedBy` marks, so a change log
  that has since dropped old entries doesn't matter) comes back into the store **exactly as it
  was** (text, author, times, read mark: `StoreDoc::restore_at`) and leaves the archive, which
  goes back to its version before the pass (`ReclaimReport.archiveUndo`); a note made again
  at that path since stays in the archive and the answer says so.

Each move is also its own entry in the change log (`delete`, summary "Moved to the archive",
`archive` = the archive's version before the move), so one note can be taken back on its own
with that entry's Undo ("Took old.md back out of the archive.").

Folding the log is not undone (it changes no file).

## 9. What the owner sees

Nothing in a chat: no capacity error, no housekeeping turns, no card. In Settings › Memory:

- the store's row says "N archived" beside its file count;
- the store's page has an **Archive** section (count and size, one line saying what it is,
  each note with its size and when it moved; a click opens it read-only, with Copy);
- the last pass reads "Done · … · to make room", then "Archived 3 notes, freed 48 KB.", with
  "Undo this pass"; a failed one also says what ① and ② did before the model failed;
- the change log shows each move with an archive glyph and its own Undo.

iOS (unchanged in this step) shows the pass summary, which carries the same sentence, and its
existing Undo for the pass; it doesn't list the archive.

## 10. Why the nightly passes were failing (step 1)

Pi and the Claude driver load the app's extensions and the engine client by path. The engine
wrote them once per process into a fresh `$TMPDIR` folder (`cypher-private-support-XXXXXX`).
macOS's `dirhelper` (daily at 03:35, `CLEAN_FILES_OLDER_THAN_DAYS=3`) empties `$TMPDIR` of
files that old under a live engine, so every Pi launched after that (resumed chats and every
memory pass) died with `Failed to load extension …: Extension path does not exist` until the
app restarted. On the owner's engine: staged 11-27 02:13, emptied 11-30 03:35, 98 failed
launches through 12-05. Now the files live under `<data>/pi-runtime/support` and are checked
against the binary's copy, and rewritten atomically when missing or stale, before every
launch (`crates/harness/src/pi/support.rs`). A failed pass also retries by itself and says
why (`MemoryPass.retries`, `retryAt`, see [Memory](memory.md) §12).

## 11. What ships with which release

| Part | Where it runs | Ships with |
|---|---|---|
| Support files under the data dir (step 1) | engine + harness | the next desktop release (macOS and Linux; the engine is in the app) |
| Pass retries and their reason (step 1) | engine; desktop and iOS Settings | engine and desktop UI: next desktop release; iOS lines: next iOS build |
| Target, reserve, reclaim request, `lastReadAt` (step 2) | engine | next desktop release |
| Archive, fixed order, undo, Settings archive (step 3) | engine, desktop UI | next desktop release |
| Archive sync | Edge ChatRoom (generic) | nothing to deploy |
| Pi Runtime | | nothing (no `pi-runtime/` change) |

Mixed versions: a pass runs on the store's host device, so reclaims start once that device's
app is updated; an older host (0.4.10 and before) ignores `reclaimRequestedAt`, so a newer
device's writes fill the reserve and are then refused until the host updates. An older app ignores the archive (its runs see no `/archive` roots, and it shows
moves as deletes). Undoing a new pass from an older app's engine puts the notes back into the
store but leaves their archive copies (a duplicate, nothing lost).

**The orphan sweep** (`docs/operations/orphan-sweep.md`) treated a ChatRoom no registry
`chats` row maps to as an orphan once idle 30 days, and memory store rooms (`mem-…`) have
never been `chats` rows; archive rooms (`mem-…-archive`), written only by reclaims, are idle
most of the time. Fixed on `cypher/sweep-rooms`: `GET /internal/chats` reports every
`memoryStores` row's store and archive ids, and the sweep keeps them, from the shared
room-owner table ([cloud-delete §5.1](cloud-delete.md#51-rooms-that-are-not-chats)). An
Edge without that fix must not run the sweep's delete.
