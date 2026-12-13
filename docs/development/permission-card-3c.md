# Permission card 3c: a deleted chat's permission traces go on its host

Branch `cypher/permission-card-3c` from `cypher/permission-card-3b` @ `bf75852c`
([permission-card-3b.md](permission-card-3b.md)); the feature commit `00c45440` was carried to
`cypher/permission-card-3c2`, where the write lock, the live check and this report were finished.
Commit only; nothing pushed. Runs 2026-12-12 20:18 – 21:40 UTC (feature), 23:30 – 23:45 UTC
(gates; stopped by the orchestrator while waiting on an approval) and 2026-12-13 00:17 – end UTC
(lock review, live check, final gates), sharing the Mac mini under the machine-wide heavy lock.

The owner's answer to permission-card-3b's open question 1 (12 Dec): each chat's provenance log
`cypher-permissions/ledger/<chat>.jsonl` is deleted when **any** chat is deleted, in the one
host-side place that sees every deletion of a chat this host hosts — including a chat deleted from
another device while the host is online — together with the Quick-chat rule cleanup.

Two answers given during this step (asked as questions, 12 Dec ~20:25 UTC):

1. **All four per-chat files go, not only the ledger**: `ledger/<chat>.jsonl`, `taint/<chat>.jsonl`,
   `denials/<chat>.jsonl`, `levels/<chat>.json`. ("All four (recommended)")
2. **One place for both**: the host's watch on chat tombstones removes the files *and* the
   "Always in this chat" rules; the rule cleanup moved out of `DeleteScratchDir`. ("Tombstone watch
   for both (recommended)")

## The place, and why

**No RPC reaches the host for every deletion.**

| how a chat is deleted | what reaches the chat's host |
|---|---|
| desktop sidebar Delete, chat hosted on this desktop | `Mutate deleteChat` on its own engine (+ `DeleteScratchDir` for a Quick chat) |
| desktop sidebar Delete, chat hosted on **another** device | `Mutate` runs on the deleting desktop's engine only (`Mutate` is not forwardable: `cypher_rpc::methods::SPECS`); the host gets **only the row's tombstone**, through the Edge. `DeleteScratchDir` is forwarded, but only for a Quick chat |
| iOS Delete, host online | `Mutate deleteChat` over the relay, the phone's own tombstones, `DeleteScratchDir` for a Quick chat |
| iOS Delete, host offline | the phone's tombstones only (synced when the host is back) |
| a project's delete (`Mutate deleteSpace`), the orphan pass (`host/spaces.rs`) | tombstones |
| a parent's cascade to its subagent chats | tombstones (`rpc/mutate.rs`) |
| engine-internal deletes: pruned plan threads (`bots/work/host.rs`), a deleted routine's or plan's sessions (`rpc/bots.rs`), memory sessions (`bots/memory*.rs`, `memory/passes.rs`), topic summary passes (`bots/topics/summary.rs`), a side chat (`session/side_chats.rs`), a failed child start (`rpc/chats.rs`) | tombstones (all through `WorkspaceHost::delete_chat`) |

`DeleteScratchDir` (3b's place) is sent only for Quick chats, so it cannot carry "any chat". `Mutate
deleteChat` does not reach the host when another desktop deletes. What **every** path does reach
the host with is the chat row's **tombstone** in the registry. So the one place is a host-side
watch on the chat list:

- `crates/engine/src/pi/forget.rs` (new): a **sweep** that runs when the watch starts, after every
  change of `WorkspaceHost::watch_chats()` (a burst settles 500 ms first) and every 10 minutes.
  It takes the chats that have traces on this device (`permissions::chats_with_traces`: the names
  of the per-chat files, the chat ids of Quick-chat rules), drops those in the live list, and keeps
  those **whose row is tombstoned** (`RegistryDoc::chat_is_tombstoned`, new: the server's
  tombstone or this device's own pending delete). For each, `pi::permissions::forget_chat` removes
  its files and rules. A chat missing from the list for another reason (a replaced registry after
  sign-out, a row it cannot read, one not synced yet) has no tombstone and keeps everything.
- Why a sweep and not a diff of the list (my first version was a diff, and its own test caught
  it): the chat list is a `watch` channel that keeps only its latest value, so a chat created and
  deleted between two looks never "leaves" it; when both happen before the host even publishes the
  list, the list does not change at all (`publish_if_changed`) and no event fires. The 10-minute
  timer is the backstop for that last case. The sweep also cleans after chats deleted while the
  engine was not running, or before this version.
- Started in `EngineCore::set_pi_runtime` (it needs the agent directory), the handle kept in
  `EngineCore::pi_forget` and aborted at shutdown like the Runtime reload task.
- It runs on every device, not only the host: a tombstoned row has no fields left, so the watch
  cannot tell whose chat it was; it does not need to — the files and rules exist only where the
  chat ran (a chat moved between hosts is cleaned on both).

## Changes

| commit | what |
|---|---|
| `00c45440` | the sweep (`crates/engine/src/pi/forget.rs`, new), started in `crates/engine/src/core.rs`; `permissions::{forget_chat, chat_files, chats_with_traces}` and the per-chat file table (`crates/engine/src/pi/permissions.rs`); `RegistryDoc::chat_is_tombstoned` (`crates/doc/src/registry.rs`) and `WorkspaceHost`'s passthrough; the rule cleanup moved out of `DeleteScratchDir` (`crates/engine/src/rpc.rs`); the shared table `protocol/vectors/permission-chat-files-v1.json`, pinned by Rust and by `pi-runtime/policy/chat-files.test.mjs` |
| (this round) lock | `crates/engine/src/pi/permissions.rs`: one process-wide `write_lock()` held across the read-edit-replace of `permissions.json` by both of the engine's writers, `save` (Settings, `rpc/pi.rs`) and `forget_rules` (the sweep). Both run on the blocking pool (`util::off_runtime`), so a `std::sync::Mutex` is right; a poisoned lock is taken over, since the guarded data is the file, not memory. Test `save_and_rule_pruning_never_drop_each_others_change`. |
| (this round) report | this file and `docs/development/permission-card-3c/*.png` |

### The lock, reviewed

The draft lock from the stopped session is sound for what it claims and is kept: before it, the
sweep could read the file, Settings could save, and the sweep's write would put the old switch
and lists back (or the reverse: a save that read before the pruning wrote brings the pruned rule
back). It does **not** cover two other writers, both pre-existing and both outside this step:

- **The Runtime** (`pi-runtime/policy/config.ts` `editUserConfig`: "Always in …" appends, the
  ledger's own edits) is another process and takes no lock, so it can still interleave with either
  engine writer. Closing that needs a lock file both sides honour (e.g. `flock` on
  `permissions.json.lock`), a cross-process change.
- **A stale Settings page.** `save` writes the UI's whole `rules` and `commands` lists. A
  Permissions page loaded *before* a Quick chat is deleted and saved *after* writes that chat's
  "Always in this chat" rules back. The lock cannot help: the window is the page's life, not the
  write. The damage heals itself: the restored rules name a chat whose row is tombstoned, so the
  next sweep (the next change of the chat list, or the 10-minute timer) removes them again. Not
  seen live; reasoned from `apply` (`permissions.rs`, `root.insert("rules", …)`).

## Tests

| gate | result | where |
|---|---|---|
| `cargo test -p cypher-engine --lib` (no default features, as CI) | **553 passed, 0 failed, 2 ignored** (552 before the lock test) | `target/pc3c2/gates2.log` |
| `cargo test -p cypher-doc --lib` | **156 passed, 0 failed** | `target/pc3c2/gates2.log` |
| `pi-runtime` `npm test` | **668 passed, 0 failed, 1 skipped** (tree of `00c45440`; only Rust changed since) | `target/pc3c2/npm-test.log` |
| clippy, CI headless set `--all-targets -D warnings` | **clean** (rc 0) | `target/pc3c2/gates2.log` |
| clippy, `--workspace --all-targets -D warnings` (macos-lint) | **clean** (rc 0) | `target/pc3c2/gates2.log` |
| clippy, `-p cypher-ui -p cypher --features cypher/dev-capture` | **clean** (rc 0; only the usual future-incompat notice for `block`, `proc-macro-error2`) | `target/pc3c2/gates2.log` |
| `cargo fmt --all -- --check` | clean | |

The tests that carry this step: `pi::forget::tests::the_host_forgets_a_deleted_chats_permission_traces_wherever_it_was_deleted`
(deleted here, deleted on another device = server tombstone only, deleted before the watch ran,
a chat merely missing from the list keeps everything) and `…::the_timed_sweep_finds_a_chat_the_list_never_showed`;
`pi::permissions::tests::{chat_files_follow_the_shared_table, a_deleted_chat_takes_its_permission_files_and_nothing_else, the_chats_with_traces_are_the_file_names_and_the_quick_chat_rules, save_and_rule_pruning_never_drop_each_others_change}`;
`registry::tests::a_chat_deleted_elsewhere_reads_as_tombstoned_on_its_host`; the Node test in
`pi-runtime/policy/chat-files.test.mjs` (the Runtime's file names follow the same table).

The race test starts both writers behind a barrier, 200 rounds, and checks that the save's switch
and the pruning both land. With the lock it passes in every order. Without the lock it fails only
when the bad interleaving happens to occur; it cannot force it (no test hooks inside the writers).
Checked both ways (2026-12-13 00:31 – 00:33 UTC): with the two `write_lock()` calls removed (a
temporary edit, not committed) the test **failed 5 runs out of 5**, each time on "the save's
switch kept", at rounds 5, 12, 21, 8 and 9 (`target/pc3c2/lockless.log`); with the committed
file it **passed 5 out of 5** (`target/pc3c2/locked5.log`). So it does catch the missing lock in
practice on this machine, though not by construction.

## Seen live vs only tested

Live check 2026-12-13 00:18 – 00:22 UTC on a private dev instance `pc3c2` (mock harness, this
branch's binary built 23:44 UTC after the lock edit), started by launchd with **HOME inside this
worktree** (`target/pc3c2/home`, plist `target/pc3c2/dev.cypher.pc3c2h.plist`), so the engine's
and UI's data lived in `target/pc3c2/home/.cypher-development/local-{engine,ui}-pc3c2`. The
Settings page shows the redirected data path, and the folder picker shows that HOME, so the
redirect held. The Quick chat's scratch folder is the engine's own, in the system temp dir.

**Seeded vs real:** the project, its two chats and the Quick chat were created through the
engine's RPC (`target/pc3c2/seed.py`: `createSpace`, `createChat`, `CreateScratchDir`,
`renameChat`). The four per-chat files of each chat (`{"seeded":"pc3c2"}` stand-ins at the
Runtime's paths) and `permissions.json` (control **on**, a Quick-chat path rule and command rule,
a project path rule and command rule) were **written by the seed script**, not by real runs: the
mock harness runs no Runtime. The **deletes were real**: right-click → Delete… → Delete in the
desktop sidebar.

| item | result |
|---|---|
| delete a project chat → its `ledger/`, `taint/`, `denials/`, `levels/` files go | **seen**: engine log `00:21:28 … removed chat=479a307d… rules=0 files=4`; the four files gone from the agent dir |
| the other chats' files stay | **seen**: the kept project chat's and the Quick chat's four files each still there |
| delete the Quick chat → its "Always in this chat" rules leave Settings → Permissions | **seen**: log `00:21:58 … chat=4c70790f… rules=2 files=4`; before: `1-rules-before.png` (npm install + the scratch-folder path, "in a Quick chat"); after: `4-rules-after-quick-delete.png` (gone) |
| the project (non-Quick) lasting rules stay | **seen**: `make …` and the `proj/build` path rule ("in proj") in both screenshots and in `permissions.json` afterwards |
| a chat deleted on another device / while the host was offline | only tested (unit test, server-tombstone case); no second device |
| the lock under real concurrent Settings saves | only tested (race test above) |

Screenshots, `docs/development/permission-card-3c/`: `1-rules-before.png`,
`2-delete-project-chat.png` (the confirm dialog), `3-project-chat-gone.png` (sidebar after the
first delete, the Quick chat's menu open), `4-rules-after-quick-delete.png`. The instance was
stopped and booted out afterwards; its data stays in `target/pc3c2/home` (scratch, untracked).

## A chat deleted while its host is offline (next round; described only)

What this step already does for it, as a side effect of keying on the tombstone: when the host
comes back and syncs, the tombstone arrives and the sweep removes the chat's **permission files and
its "Always in this chat" rules** (covered by the unit test's "deleted before the watch ran" case;
not seen live — there was no second device). Limits: the Edge collects tombstones after 30 days
(`apps/edge/src/registry/registry-room.ts`, daily alarm); a host away longer, or one whose registry
is reset, never sees it and keeps them.

What is still left on the host, and what removing it would need:

| left behind | needs |
|---|---|
| the Quick chat's scratch folder | the host deletes `<its scratch root>/<chat id>` for a tombstoned chat id: the folder shape is the identity (`scratch-folder-v1.json`), so no row is needed — `session::scratch::delete` takes `(chat_id, path)` and checks the path is the one it minted; the sweep can build that path itself. |
| the chat's pi session file | `SessionForks::delete_chat_session(&Chat)` needs the row (`harness_session_id`, `cwd`, `device_id`), and a tombstone carries no fields. The sweep would have to remember the hosted chats' last live rows (a map instead of the live id set; persisted, for a host that restarts before the tombstone arrives) or scan the managed session directory for files no live row names. |
| a run still going on the host | `sessions.interrupt(chat_id)` before the file goes (a live pi child writes it back), as `Mutate deleteChat` does |
| the chat doc snapshot | `doc_host.purge_chat(chat_id)` |
| the phone's notice | "its quick-chat folder stays on the device until it's back online" would become true only once the above lands; then reword it (`WorkspaceStore.deleteChat`) |

The same gap exists **today for an online host** when a desktop deletes a chat hosted on another
device: that desktop's `Mutate deleteChat` runs on its own engine, so the host never interrupts the
run or deletes the pi session file (`rpc/mutate.rs` does both only for `chat.device_id ==
workspace.device_id()`). Moving that teardown into the same tombstone sweep would fix both cases at
once.

## Where the brief was wrong

This round's brief (2026-12-13):

- Nothing wrong found in it. Its facts checked out: the leftover lock diff (+14 lines), the gate
  counts in `target/pc3c2/{tests,npm-test}.log` (552/0/2, 156/0, 668/0/1), the Runtime keying
  per-chat files by `CYPHER_CHAT_ID`, and the HOME redirect working. "A fresh instance has
  permission control off" was not checked: the seed turned it on before I first looked (the page
  then showed "Permission control is on").
- One addition: the lock alone does not make Settings and the sweep safe together; a Settings
  page opened before a delete can still restore the rules (above, "The lock, reviewed").

The feature round's brief (2026-12-12):

- **"in the same place as the rule cleanup"** could not be the place: `DeleteScratchDir` is sent
  only for Quick chats, so a project chat's log never passes through it; and nothing at all is sent
  to the host when the deleting client can't reach it. (The brief anticipated this; the rule cleanup
  moved to the new place instead, on the owner's answer.)
- **"where the host … drops the session"** — there is no such place for a deletion made on another
  desktop: the host drops a chat's run and pi session file only inside `Mutate deleteChat`, which
  runs on whichever engine received it and is not forwardable. A desktop deleting a chat hosted
  elsewhere leaves the host's run and session file alone (pre-existing gap, above).
- **"the provenance log"** is one of four per-chat files the permission system keeps
  (ledger, taint, denials, levels); the other three outlived a deleted chat the same way. All four
  go now (owner's answer).
- **3b's report claimed `DeleteScratchDir` is "the one place every client's Quick-chat delete
  reaches on the chat's host"** — true only while the host is online; and it was never a place for
  non-Quick chats. Replaced here.

## Open questions

1. **Cross-process lock.** Should the engine and the Runtime share a lock file for
   `permissions.json` (the Runtime's appends can still interleave with Settings saves and the
   sweep)? Pre-existing for Settings vs Runtime; this step adds one more engine-side writer.
2. **Stale Settings save.** Accept self-healing (next sweep removes rules restored by a stale
   page), or make `save` merge lists against what it read when the page opened (a three-way merge
   by rule identity)? Recommendation: accept for now; it heals within 10 minutes and the rule is
   for a deleted chat, so nothing can use it.
3. **Moving the host-side teardown of a chat deleted elsewhere** (stop its run, delete its pi
   session file and doc snapshot) into the same tombstone sweep: fixes a pre-existing gap for
   desktop-deletes-remote-chat as well as the offline case (section above). Next round?
4. **agy:** the Antigravity driver is not on this branch; when it merges, check that it names the
   per-chat files by `CYPHER_CHAT_ID` like Pi (`crates/harness/src/pi/spawn.rs`) and Claude
   (`crates/harness/src/claude/spawn.rs`) do, or the sweep misses its files.

## Left behind

- `target/pc3c2/` (untracked scratch): the rig (`seed.py`, both plists, `locked.sh`,
  `tests.sh`, `clippy.sh`, `gates2.sh`, shim, staged runtime) and the instance's data under
  `target/pc3c2/home`. The old instance's data under `~/.cypher-development/local-*-pc3c2`
  (from the stopped session, including a half-seeded project) was not touched or removed.
- No simulator, no other dev instance; launchd job `dev.cypher.pc3c2` booted out.
