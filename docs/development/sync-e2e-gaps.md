# Sync, E2E and deletion gaps closed before `auto` encryption (2026-12-14)

Branch `cypher/sync-e2e-gaps`, from `origin/main` = `1d53fa62` (0.4.14). Commit only:
nothing pushed, no PR, no tag. Unattended step; no dev instance was started (see "Not done").

All six gaps were still on `1d53fa62`. Each has a fix and tests that fail on `1d53fa62` and
pass on the branch. Line numbers below are `1d53fa62`'s.

| # | Gap | Commit(s) |
| --- | --- | --- |
| 1 | `encryptChat` / `cancelEncryptChat` answer OK for a write that never happened | `56dd44f7` |
| 2 | an encrypted memory store's `-archive` syncs plaintext | `f218b23f` |
| 3 | iOS `sealedForWrite` drops clears (and every value) without a key | `44e5c960` |
| 4 | close-pass failure read-modify-write in `summary.rs` | `5c1f268e` |
| 5 | memory reads open rooms no `memoryStores` row owns | `cbbfeefd` |
| 6 | deletes take only direct children; late writes revive a deleted chat | `797cf3b5` (Rust, TS, Edge), `bf3b07c5` (iOS), `21a09a80` (two engine tests that relied on reviving) |
| — | `cargo fmt`, one clippy collapse | `1881c5c1` |
| — | docs: this report; `protocol/README.md`, `docs/design/cloud-delete.md`, `docs/design/e2e-chats.md`, `docs/design/registry-sync.md` | (report commit) |

## How "fails on main" was checked

The fixed source files were swapped for `1d53fa62`'s, keeping the new tests and only these
test seams (no behaviour): `Bots::set_topic_pass_failed_hook` and its call in
`pass_failed`, `Memory::seed_archive_file`, `FINAL_TOMBSTONE_KINDS = []` in the doc crate;
on iOS an empty `RegistryDoc.held`, `writeHeld() -> 0`, `finalTombstoneKinds = []` and
`chatAndDescendants` written as main's rule (the chat and its direct children). Script:
`target/scratch/swap.py` (not committed). Then the same tests ran on the fix.

| Suite | On `1d53fa62` (+ seams) | On the branch |
| --- | --- | --- |
| engine `it`, the 6 new tests | 0 passed, 6 failed | 6 passed |
| `cypher-doc` lib | 159 passed, 5 failed (`shared_vectors_final_tombstones`, `shared_vectors_apply_op`, `shared_vectors_convergence`, `a_replica_that_missed_a_chats_delete_cannot_bring_it_back`, `a_chat_deleted_elsewhere_reads_as_tombstoned_on_its_host`) | 164 passed |
| iOS: `E2ERegistryTests`, `SealedWritesVectorTests`, `ChatDeleteVectorTests`, `RegistryCoreVectorTests` | 11 passed, 7 failed (the 7 new or changed tests) | 18 passed |
| Edge `registry-core.test.ts` | not run on main (the new vector cases are the TS mirror of the Rust ones that fail) | 34 passed |

## 1. `encryptChat` / `cancelEncryptChat`

**On main:** yes. `crates/engine/src/rpc/mutate.rs:164` and `:173` call
`set_chat_encrypt_requested`, which returns `Ok(false)` when this device has no row for the
chat (`crates/doc/src/registry.rs` `row_exists` guard), and the RPC discarded it with `?`
and answered OK.

**Cause:** a chat created on another device that hasn't synced here yet: the request or the
cancel wrote nothing, and the owner was told it worked. This is how the
`cancelling_before_the_switch…` flake (PR #103) hid.

**Fix:** both ops answer `Failed("This chat hasn't reached this device yet. Try again in a
moment.")` when nothing was written (`chat_row_written` in `mutate.rs`).

**Test:** `e2e::conversion::an_encryption_request_on_a_chat_this_device_lacks_is_refused`:
B gets the registry 2 s late; both ops on the missing row must error, then both land once the
row arrives. On main: `encryptChat on a missing row: Ok(Object {"ok": Bool(true)})`.

**Left open:** other `Mutate` ops drop the same bool (`setChatArchived`, `setChatPinned`,
renames, `setChatActivity`, …). Not changed: out of this brief, and an archive or pin of a
not-yet-synced chat is a different user story. Listed for a follow-up.

## 2. An encrypted memory store's archive

**On main:** yes. `WorkspaceHost::doc_e2e` (`crates/engine/src/host/workspace_host/encryption.rs:26`)
looked for a `chats` or `memoryStores` row with the doc's own id. The archive
(`<store id>-archive`, `MemoryScope::archive_id`) has no row, so `doc_encrypted` was always
false for it and it synced in `chat2` in plaintext. The memory code itself
(`crates/engine/src/memory/archive.rs`) was not the cause.

**Fix:**

- A doc's encryption is read from the row that **owns** it by the room-owner table
  (`cypher_proto::rooms::ROOM_OWNERS`, already the sweep's source of truth):
  `RegistryDoc::doc_owner`, `WorkspaceHost::doc_owner`, `doc_e2e` → `DocKey {kind, id, e2e}`.
  The archive is in `e2e1` exactly when its store is, sealed under the **store row's** keys
  (`ChatRoomKeys::load`), its re-key is the store host's (`count_seals`), and so is its stub
  (`spawn_stub`).
- A conversion converts every doc its row owns (`crates/engine/src/e2e/convert.rs`): in the
  `keyed` step each other doc this host holds (`DocHost::has_doc`) and hasn't stubbed is
  seeded into `e2e1` first (`seed_owned_docs`), and gets a conversion row of its own
  (`parent = memoryStores/<id>`, `step_owned_doc`) that waits for the store's switch, then
  drains `chat2` and posts the stub like a chat.
- A store switched before its archive followed (an older version) gets the same conversion
  from `discover()`, seeded from this host's copy, its drain starting at `chat2` cursor 0.

**Tests:**

- `e2e::conversion::an_encrypted_stores_archive_is_encrypted_too`: an encrypted chat writes to
  `/you` (store encrypted), a note goes into the archive; it must reach `e2e1/<archive>`, its
  `chat2` room is absent or a stub, device B reads it through WatchMemory, and the canary is
  nowhere on the mock Edge (backups included). On main: `the archive follows its store`.
- `e2e::conversion::converting_a_store_converts_its_archive`: a plaintext store with a
  plaintext archive is converted by an encrypted chat's write; both docs end seeded in `e2e1`
  with `chat2` stubs, B reads the archive, no canary on the Edge. On main: the archive stays
  plaintext.

**Verified:** the two flows above, two engines and the in-process Edge. **Inferred, not
tested:** the older-version path (a store already `on` with a plaintext archive): `discover()`
creates the conversion; nothing seeds that state in a test. An archive that exists only on the
server, not on the store's host, is not converted (archives are written by the host's passes,
so this should not happen).

## 3. iOS writes to an encrypted row without its key

**On main:** yes. `RegistryDoc.sealedForWrite` (`apps/ios/Cypher/Sync/RegistryCore.swift:686`)
returned `set.filter { rule.standIn($0.key) == nil }` without a write key (`:700`): clears and
values alike were dropped, for every encrypted kind (chats, sessions, bot records, stores).

**Fix:** the desktop's rule from #108, now written once as
`protocol/vectors/sealed-writes-v1.json` and run by both sides:

- a cleared sealed field is written, with its `<field>Sealed` twin cleared;
- a value waits in `RegistryDoc.held` (with the field's clock) and `writeHeld()` writes it
  sealed when the key ring changes (`WorkspaceStore.resealIfDue`, called from
  `keysChanged`), unless another device wrote the field since; a later write of the field by
  the phone replaces it; a row that is gone drops it;
- a value that is its own stand-in is left out;
- nothing is written plain. The pure part is `E2EFields.keylessWrite`.

**Tests:** `SealedWritesVectorTests` (iOS) and `shared_vectors_sealed_writes_without_a_key`
(Rust, passes on main: the desktop was already right) run the same 7 cases;
`E2ERegistryTests.testWithoutAKeyAClearLandsAndAValueWaitsForTheKey` and
`testAHeldValueGivesWayToANewerWrite`. All three iOS tests fail on main.

**Left open / not ported:** the desktop's read-modify-write guard
(`drop_unopened_write_backs`, a value equal to the stand-in the row shows) is not ported: the
phone's writers of sealed fields (rename, `resealTitles`) write new values, not values they
read; not audited further. Held values are not persisted (same as the desktop): a key that
never arrives loses them at restart. `writeHeld` runs on key-ring changes only, not on every
registry change as on the desktop (inferred enough: a phone with its ring opens every row's
keys).

## 4. `summary.rs` read-modify-write

**On main:** yes, at `crates/engine/src/bots/topics/summary.rs:382-411` (`pass_failed`; the
brief's `:398` is inside it). It awaited `drop_pass_chat` (`:390`), read the topic row
(`:392`), then wrote `summaryState`, `pass`, `title` and `summary` back (`:405-410`).

**Cause:** two bugs in one write.
- A `finish_topic` from the pass landing during the await, or between the read and the write
  (the BotTool RPC runs on another task), was overwritten: the topic went back to
  `pending`, was re-run, and after three attempts its model summary was replaced by the
  fallback.
- The `title`/`summary` it wrote back were values it had only read: on a host without the
  workspace's key they are the `null` stand-ins, and the write (since #108, a clear) wiped
  them everywhere.

**Fix:** `WorkspaceHost::update_record_with` reads, decides and writes one record under the
registry lock. `pass_failed` writes only `summaryState` and `pass`, plus `title`/`summary`
when it makes the fallback, and leaves a `done` or `fallback` topic, or a topic that is gone,
alone.

**Test:** `bots::topics::a_failed_pass_leaves_a_summary_that_landed_meanwhile`: a silent
pass fails; the test hook (`Bots::set_topic_pass_failed_hook`) writes what `finish_topic`
writes between the read and the write. On main the topic ends `Running` (set back to
`pending` and re-run); on the branch it stays `done` with the landed title and summary. No
sleeps order clocks; the test polls ticks with a deadline.

**Left open:** the stand-in case has no engine test of its own (it needs a host running topic
passes for a workspace whose key it lacks); the fix removes the write-back, which the code
shows.

## 5. Memory rooms without a row

**On main:** yes. `Memory::open` (`crates/engine/src/memory.rs:190`) opened the doc (which
dials `chat2/<store id>`) for reads: the app's view (`:625`), `WatchMemory` (`:646`), the
memory tool's reads and a run's memory prompt. No `memoryStores` row was made for a store no
one had written, so the sweep's room-owner table didn't know the room.

**Fix:** reads of a store without a row open nothing (`open` → `Option`, `open_owned` for any
doc of the row; the view shows an empty store; `WatchMemory` starts watching the doc once the
row appears). Writes make the row first (`open_for_write(scope, doc_id)` calls `ensure_row`),
so every room the engine dials has its owner row. I did not call `ensure_row` on reads: it
would make the viewing device the store's host (`hostDeviceId`), which decides who runs its
passes and conversions.

**Test:** `bots::memory::only_a_store_with_a_row_opens_its_room`: the app's view, a run and
the memory tool's view and search on a store never written; no open `mem-` doc may lack an
owner row, and none is made; the first write makes the row, then the doc. On main:
`rooms no row owns: ["mem-p-sp-quiet"]`.

**Left open:** header-only rooms that older versions already made stay on the Edge, unowned;
they are empty, so the orphan sweep deleting them loses nothing.

## 6. Deletes and late writes

**On main:** yes, three parts.
- Desktop `DeleteChat` (`crates/engine/src/rpc/mutate.rs:202-240`) tombstoned the chat, then
  each **direct** child (`child_chats`, `:208`) in a spawned task, one batch each.
- iOS `deleteChat` (`apps/ios/Cypher/Sync/WorkspaceStore.swift:536`) the same, direct
  children only.
- The merge revived a tombstone with any newer `upsert` (`crates/doc/src/registry/core.rs:201`,
  `apps/edge/src/registry/registry-core.ts:135`, `RegistryCore.swift`), and
  `WorkspaceHost::claim_chat` (`crates/engine/src/host/workspace_host.rs:555`) upserted a
  chat it read as missing, a deleted one included: the next message of a run still going on
  any device brought the row back (docs/design/cloud-delete.md "Tombstone-then-revive").

**Fix (follows the sync layer's own mechanism, the shared merge):**
- `chats` and `sessions` tombstones are final: `finalTombstones` in
  `registry-core-v1.json`, `FINAL_TOMBSTONE_KINDS` / `tombstoneIsFinal` in Rust, TypeScript
  and Swift. A delete of such a row wins whatever its clocks say and no op revives it. Order
  doesn't matter: the row is deleted once any delete landed, with the newest delete's clock
  (new `convergence` case over every permutation). Other kinds keep the old rule (memory
  stores, for one, are meant to be revivable).
- Deletes take every descendant: `cypher_proto::chat_tree::chat_and_descendants` (and the
  Swift twin `chatAndDescendants`), vector `chat-delete-v1.json`;
  `RegistryDoc::delete_chat_tree` writes the chat and all descendants with their session
  rows in one batch; the desktop then interrupts runs and tears docs down in the background.
- `claim_chat` of a chat this device knows is deleted writes nothing.

**Tests:**
- `sync::workspace_sync::a_deleted_chat_and_its_descendants_stay_deleted_everywhere`: two
  engines through the mock registry server (it merges with the same `apply_op`); a parent with
  child, grandchild and great-grandchild; after `deleteChat` all four are gone on A at once,
  on B, and as tombstones on the server; B's claims of two of them afterwards bring nothing
  back. On main: `A deleted the whole tree in the call` fails.
- `registry::tests::a_replica_that_missed_a_chats_delete_cannot_bring_it_back`: B claims and
  writes a status with clocks after A's delete (`set_clock_for_tests`, no sleeps) before it
  hears of it; server, A and B all end deleted.
- Vectors in Rust, TS and Swift: `finalTombstones`, two new `applyOp` cases, one new
  `convergence` case; the old revive case now uses `spaces`. `ChatDeleteVectorTests` /
  `chat_delete_vectors.rs`.
- Changed because they relied on a revive: `a_chat_deleted_elsewhere_reads_as_tombstoned_on_its_host`
  (doc), the Edge workerd test `keeps a chat whose row is revived within the grace` (now: a
  late write can't revive it and the wipe runs), `repos::diff_sync_churn::chat_flap_keeps_entry_until_absence_is_sustained`
  (the flap comes back as another chat on the checkout), and
  `sessions::side_chats::failed_promotion_retains_temp_state_and_retries` (the deleted parent
  stays deleted, so the retry is refused the same way and the side chat stays temporary). The
  last one lost its "retry succeeds" half: with final tombstones there is no way to bring a
  deleted parent back, and I found no other transient promotion failure to inject in time.

**Left open:**
- **Ship order:** the server-side half is the Worker's merge. Until the Worker is deployed
  with it, a late upsert from a device that hasn't heard of the delete still revives the row
  on the server; clients that saw the tombstone no longer send one. Deploy the Worker first,
  then desktop and iOS.
- A tombstone the registry's 30-day GC has dropped can be created again by a very late
  writer (its wipe has run by then; the room comes back empty).
- Shipped clients (0.4.14, iOS 55) merge locally with the old rule. The server ignores their
  late upsert, so the row stays deleted everywhere, but such a client can show the row locally
  until its next state frame (inferred from the merge code, not run).
- A run's commands for a deleted chat still run on its host until interrupted; they just
  can't bring the row back.

## Gates

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| headless clippy (`scripts/check.sh lint` shape, `-D warnings`) | clean |
| headless `cargo test` (`rust-test` stage shape, outside the sandbox) | 1994 passed, 3 failed, 13 ignored. Of the 3 (all in engine `it`): `chat_flap_…` and `failed_promotion_…` relied on reviving a chat (fixed in `21a09a80`, then pass); `sync::local_first::headless_sign_out_closes_joined_edge_rooms_and_stops_daemon` timed out ("headless IPC did not start") under the parallel run and passed alone. Not checked against main. Engine lib 575; doc 164; proto 169 + vector tests |
| engine `it` again on the final code (`21a09a80`, outside the sandbox) | 459 passed, 0 failed, 5 ignored |
| Edge | `tsc` (both configs) clean; unit 460/460; workerd 140/140 |
| iOS (Xcode 27.2 via `DEVELOPER_DIR`; CI pins 27.1) | focused classes 18/18; full `CypherTests` 966 run, 0 failures, 7 skipped |
| `swift-format lint --strict` on the touched Swift files | clean (27.2) |
| `python3 scripts/tests/check-doc-links.py` | clean |

## Not done

- No dev instance was built or restarted, and nothing was checked live against a real Edge
  or the owner's devices: this step was unattended and commit-only. Every result above is
  from tests (two engines and an in-process Edge, workerd, the iOS simulator).
- Simulator left for cleanup: `7C750330-123D-4CDC-B596-682F66875F76` ("sync-e2e-gaps",
  iPhone 17, iOS 27.2), shut down.
- Releases needed: Worker (merge rule, cloud-delete test) first; then desktop/engine
  (items 1, 2, 4, 5, 6) and iOS (items 3, 6). No Runtime change.

## What the brief got wrong

- **Item 1, "drops its bool argument".** The RPC has no bool argument. The dropped bool is
  the return value of `set_chat_encrypt_requested` (did the row exist).
- **Item 2, where it lives.** The brief pointed at `crates/engine/src/bots/memory*`. The
  archive is `crates/engine/src/memory/archive.rs`, and the bug was not in memory code at
  all: it was the doc → row lookup in `workspace_host/encryption.rs`, which only matched rows
  by the doc's own id. A converted store's existing archive also needed the conversion
  machinery taught about a row's other docs.
- **Item 3** is right, and wider than "encrypted chats": the drop applied to every encrypted
  row kind, and the phone had no place to keep a value until its key arrived.
- **Item 4, `summary.rs:398`.** On `1d53fa62` the read is at `:392` and the write at
  `:405-410`. The bigger window is not between those lines but the `await` before the read
  (`drop_pass_chat`), and the write didn't check whether the topic was already done.
- **Item 5, the fix shape.** "make every opened memory room owned/recorded" taken literally
  (`ensure_row` on every open) would make any device that merely looks at a store its host.
  Reads of a store without a row now open nothing instead; writes create the row first.
- **Item 5, the docs.** There is no `docs/development/*sweep*`; `cypher/sweep-rooms` is merged
  (`9fcdb8d4`, PR #102) and its notes are `docs/design/cloud-delete.md` §5.1.
- **Item 6.** Right about the clients. Two things it didn't say: the Edge's deferred wipe
  already tombstoned grandchildren server-side, one level per 24 h grace (§3.3), so they
  were not left forever; and the resurrection also came from the **deleting** device's own
  late claim, not only from another device.
