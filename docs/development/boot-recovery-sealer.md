# Boot recovery before the E2E sealer (2026-12-11)

Branch `cypher/boot-recovery-sealer`, from `origin/main` = `f791385f` (0.4.12). Commit only:
nothing pushed, no PR, no tag.

## Root cause

**Confirmed by tests** (the three new engine integration tests, run on unfixed 0.4.12 code
plus a read-only test accessor; log of that run below):

- Boot recovery writes an encrypted chat's session row before the key ring exists in the
  engine. `EngineCore::assemble_with_profile_locked` runs `recover_stale` (which calls
  `recover_open_questions`), `recover_orphaned_subagents` and `recover_goals`
  (`crates/engine/src/core.rs:194-211` in 0.4.12); `runtime.rs` attaches the sealer with
  `core.set_e2e` afterwards (`crates/engine/src/runtime.rs:492`). The tests assemble in the
  same order.
- Without a write key, `seal_set` (`crates/doc/src/registry/sealing.rs:129-143` in 0.4.12)
  removed **every** sealed field from the write, with only the WARN. The plain fields of the
  same op (for example `status`) were still written.
- Result seen by the other device after A's restart: `status: Idle` together with the old
  question (`asking`), the old `progress` and the old `notice`. A subagent that was running
  when the engine died was never settled on the row (B kept seeing it `running`).

Failing run on unfixed code (`f386c78b`, test commit):

```
boot_recovery_clears_an_encrypted_chats_question_progress_and_notice_everywhere ... FAILED
  stale question on B: Session { status: Idle, …, progress: Some(… "PROGRESS-CANARY-2" …),
  notice: Some(… "NOTICE-CANARY-3" …), asking: Some(SessionAsk { request_id: "q-stale", … }) }
a_key_that_opens_late_writes_what_waited_for_it ... FAILED
  the dead question is gone: left Some(SessionAsk { request_id: "q-stale", … }) right None
orphaned_subagents_of_an_encrypted_chat_settle_with_their_task_intact ... FAILED
  (wait_for timed out: B never sees the orphaned run settled)
test result: FAILED. 0 passed; 3 failed
```

**Confirmed by reading the code:**

- The writes that boot recovery makes are almost all **clears**. `write_status` builds a fresh
  in-memory `Session` with `progress`, `notice`, `recovery` and `subagents` empty, and
  `asking` from the open questions (none, once a dead run is settled). The WARN on the
  owner's MacBook, `dropped=[asking, notice, progress, recovery, subagents]`, is consistent
  with all five values being `null`. A clear needs no key: `cypher_e2e::fields::seal_fields`
  writes `f: null, fSealed: null` for a null value without using the key. The 0.4.12 code
  dropped those clears anyway.
- The in-memory state (`statuses[chat].asking`) records the cleared value. `sync_asking`
  compares only against that state, so it sees no change and does not rewrite the row.

**Inferred, not tested:**

- How long the stale value lasts. Every `record_session` writes all five sealed fields, so
  the next session write after the sealer is attached (the chat's next turn or status
  change) does clear them. For a chat nobody touches again, that can be indefinite.
- The "key ~30 s late" case. In the app the key ring loads from disk with no network
  (`Keyring::open`), and `set_e2e` runs in the same boot right after assembly. So the
  normal boot gap is short. A key that is really late or never arrives comes from a missing
  or unreadable ring file (`forget()` on sign-out, a re-paired device) or a device that
  hasn't been approved yet. The late-key test simulates this by deleting the ring file and
  unlocking later with the recovery passphrase.

## The fix

**`cypher-doc`** (`crates/doc/src/registry/sealing.rs` `seal_set`, `can_write`;
`crates/doc/src/registry.rs` `seal_for_write`, `drop_unopened_write_backs`, `note_held`,
`write_held`, `held_fields`, `has_held`, `sealed_unopened`). These are the rules when there
is no write key (no sealer yet, or no key for the row):

1. **A cleared sealed field is always written**, as `f: null, fSealed: null`. There is
   nothing to hide, and a stale sealed value must not outlive the clear.
2. **A value is held** for each row and field in `RegistryDoc::held`. It is written sealed
   as soon as a key opens: `set_sealer` calls `write_held`, and so does the engine on every
   key-ring change and every registry change. A later write of the same field by this device
   replaces the held value. A newer write of the field by another device drops it (checked
   by the field's clock). A row that is gone drops its held values. A held subagent list is
   fitted to the record cap the way `write_session` fits it.
3. **A value that would put a stand-in back is left out**, as 0.4.12 did with every value.
   This covers two cases:
   - the value is its own stand-in, which is exactly what a read without the key returns
     (a title placeholder);
   - the field doesn't open on this device, and the value's stand-in equals the one the row
     shows. This is a typed read-modify-write of the row. Re-encoding can add defaults, for
     example `child.profile.tools: []`, so the value needn't equal the stand-in byte for
     byte.

   If such a value were held and sealed later, it would replace the real value with the
   stand-in.
4. Nothing is ever written in plaintext.

The in-memory state no longer claims a write that didn't happen. A clear is written. A value
is queued, in memory, until a key opens. In both cases the log says which fields were held
or left out.

**`cypher-engine`**:

- `core.set_e2e` (`crates/engine/src/core.rs:466-497`):
  - after attaching the sealer it settles what boot recovery left;
  - its background task now wakes on key-ring changes (`keyring.watch()`) as well as
    registry changes, and runs `reseal_due`, `WorkspaceHost::write_held` and
    `SessionsEngine::recover_orphaned_subagents_held`.
- `recover_orphaned_subagents` (`crates/engine/src/session/engine/recovery.rs:33`, `:83`):
  - It no longer rewrites a session row that has a sealed field this device can't open. Its
    read shows stand-ins, so writing it back would replace every run's task with `""` (or
    clear the progress).
  - It remembers such rows instead (`Inner::orphans_unread`).
  - `recover_orphaned_subagents_held` (`:49`) settles them once the key opens. A row the
    engine has written since (it has an in-memory status or a run) is dropped from that
    wait, because its subagent list is then the engine's own.

I did not move boot recovery after `set_e2e`. That would also move it after the bots'
unattended listener, memory and topics are attached, and so change what recovery triggers.
The doc-level rules cover every writer, whenever the key arrives.

## Writers checked

Every registry write of a sealed field goes through `RegistryDoc::seal_for_write`. That
covers:

- `write`: every `set_*`, `rename_*`, `upsert_chat_with`, `claim_chat`, `upsert_bot`,
  `update_bot`, `set_chat_last_message`, `touch_chat_activity` and the other typed writers;
- `write_session` (`upsert_session`);
- `put_record` and `update_record` (every bot record kind, memory stores);
- `switch_row_on`.

The remaining paths are:

- `reseal_row` / `reseal_due`: opportunistic. They write only when sealing worked and never
  hold anything.
- `write_raw` callers `set_row_e2e` and `clear_row_e2e`: the `e2e` field only, not sealed.
- `delete_row_ops`: deletes.
- `apply_state` re-seed: re-pushes rows as stored, already sealed.

Boot paths (before `set_e2e`):

| Path | Writes | Status |
| --- | --- | --- |
| `recover_stale` | `publish(Done)`; `settle_dead_run` (chat doc only, reads the chat row's `child`, whose stand-in keeps `parentChatId`); `set_status` → `write_status` → `record_session` (clears; `asking` = kept own questions) | covered by rules 1–2; tested |
| `recover_open_questions` (called from `recover_stale`) | same as above for rows claiming a run | covered; tested |
| `recover_orphaned_subagents` | read-modify-write of this device's session rows | guarded and deferred; tested |
| `recover_goals` | `set_goal_ask` → `sync_asking` → `record_session` with the goal's ask (a value) | held, written when the sealer attaches (rule 2); not tested end to end |
| `WorkspaceHost::open` | own device row | no sealed fields |
| `Bots::new`, `Memory::new`, local import | any write goes through the same doc paths | not examined individually |

Read-modify-write sites audited for writing stand-ins back:

| Site | Finding |
| --- | --- |
| `crates/engine/src/host/workspace_host/entities.rs:233`, `:251`, `:259` (`upsert_chat` of a read chat) | `title` / `lastMessagePreview` / `child` are caught by rule 3 (`child` re-encodes with `profile.tools: []`, which is exactly why rule 3 compares stand-ins) |
| `upsert_bot` | creation only |
| Bot record kinds with `Omit` stand-ins | the typed decoders drop a record whose required fields are `null`, so there is nothing to read-modify-write |
| `crates/engine/src/bots/topics/summary.rs:398` | writes a segment's `title`/`summary` from a read in a failure branch. A `Null` stand-in read there writes back `null`, which rule 1 now clears. **Not fixed** (see "Not verified / left open") |

## Commits

| sha | subject |
| --- | --- |
| `f386c78b` | Boot recovery tests for encrypted chats' session rows (fail on 0.4.12) |
| `295ae04f` | Encrypted rows: clears always land, values wait for the key |
| `faec348a` | Boot recovery tests restart without a pause; design doc states the new rule |
| (this file) | Boot recovery and the E2E sealer: report |

## Gates

| Gate | Result |
| --- | --- |
| `cargo test -p cypher-doc` | 155 + 2 + 4 passed, 0 failed (7 new tests in `registry::tests::sealed`; that group ran 5× green) |
| `cargo test -p cypher-engine --lib` | 533 passed, 0 failed, 2 ignored (pre-existing) |
| `cargo test -p cypher-engine --test it`, in the sandbox | 428 passed, 6 failed, 5 ignored (pre-existing). The 6 are the known sandbox-only tests: 5 `repos::repos_diffs_terminals` pty/file-watch tests and `sync::device_routing::terminal_stream_proxies_over_the_relay` |
| the same 6, **outside the sandbox** (escalated, `-- repos::repos_diffs_terminals sync::device_routing::terminal_stream_proxies_over_the_relay`) | 26 passed (the filter matched 26), 0 failed → `it` total 434/434 |
| new `e2e::boot_recovery` tests | 3/3. Stability, all in the sandbox: whole `e2e::` group 5× (35 passed each) on `295ae04f`, then without the restart pause 6× alone and 3× within the group |
| `cargo fmt --all --check` | clean |
| `cargo clippy -p cypher-doc -p cypher-engine --all-targets -- -D warnings` | clean |

The full `it` and lib runs were on `295ae04f`. `faec348a` changes only the new test file
(it removes the pause) and the design doc; after it I re-ran the e2e group, fmt and clippy.

## What was verified and what was not

Verified:

- The three engine scenarios, through two engines and a mock Edge:
  - a dead question, progress and notice are cleared on the other device after a restart;
  - a key that opens late (ring file deleted, then unlocked by passphrase) writes the
    question that waited for it, sealed, with no plaintext on the wire;
  - an orphaned subagent of an encrypted chat settles with its task intact.
- The doc rules in unit tests:
  - a clear without a key is written;
  - a value without a key waits and is written sealed;
  - a later write replaces the held value;
  - another device's newer write wins over a held value;
  - a read written back keeps the sealed values;
  - an own-stand-in value is not held.

Not verified / left open:

- No live check: no dev instance, no real Edge, no owner device. The Dev App was not rebuilt
  or restarted (this step was commit-only and unattended).
- `recover_goals` writing a goal's ask through the held path has no end-to-end test (the
  doc rule it relies on is unit-tested).
- A key that **never** arrives: the clear is written; a held value stays in memory and is
  lost on restart. Held values are not persisted, so a held chat rename or bot field typed
  on a device without the key is lost at restart. Session rows are rewritten by the next
  boot anyway.
- `Null` / `Omit` stand-in read-modify-writes: a `null` read from a stand-in cannot be told
  apart from a real clear at the doc level. Session rows are guarded in the engine. The
  segment close-pass failure branch (`summary.rs:398`) is not guarded. It needs a host that
  runs topic passes for a workspace whose key it lacks.
- Pre-existing timing pauses in `crates/doc/src/registry/tests.rs`, left as follow-ups and
  not rewritten:
  - line 1133 (`sleep(2ms)`);
  - `a_shipped_clients_rename_shows_and_is_sealed_again`, two `sleep(3ms)` calls around
    lines 2358 and 2362.

  `crates/engine/tests/it/e2e/conversion.rs` `restart` has the same 100 ms pause I removed
  from the new tests. The new doc tests order replica clocks with `HlcClock::starting_at`
  (`#[cfg(test)]`), not pauses.

## iOS, Worker, releases

- **iOS**: not affected by this bug. The phone runs no boot recovery and writes no session
  rows. Its `RegistryCore.sealedForWrite` (`apps/ios/Cypher/Sync/RegistryCore.swift`) still
  has the 0.4.12 rule: without a write key every sealed field, clears included, is dropped.
  Parity was not changed here, and this rule has no shared vector.
- **Worker/Edge**: no change. The Edge does not validate sealed fields, and a
  `f: null, fSealed: null` write is an ordinary field write. The Worker's notification state
  reads the plain `asking`, so it now sees the clear too.
- **Releases needed**: desktop/engine only (`cypher-doc` + `cypher-engine`). No Worker
  deploy, no Runtime, no iOS build.

## What the brief got wrong

- **"drops the sealed fields … with only a WARN" as a boot-only, no-sealer problem.**
  - The drop was the rule for any write without a write key, not only before `set_e2e`. It
    also happened with the sealer attached but no key for the row, on every writer (chats,
    bots, bot records, memory stores), not just session rows.
  - It also dropped **clears**, which need no key at all. Dropped clears are what left the
    stale values.
- **"a stale `asking` could stay in the registry forever."** Not forever in general. Every
  later session write of that chat after the sealer is attached writes the clear. It stays
  until the chat's next status change, which for an untouched chat can be indefinite.
- **The list of boot recovery paths** names `recover_stale` / `recover_open_questions` /
  `recover_goals`.
  - It misses `recover_orphaned_subagents`, which is the one that read-modify-writes rows. It
    needed its own guard: with values now held, it would otherwise have sealed the
    stand-in's empty tasks over the real ones.
  - `recover_open_questions` is not called from `core.rs`; `recover_stale` calls it
    (`recovery.rs:247` in 0.4.12).
- **"the key arriving ~30 s late"** is not how the host normally gets its key. The ring is
  read from disk at boot, without network, and attached in the same boot. Late or missing
  keys come from a lost or unreadable ring file or an unapproved device.
- Line numbers in the brief held: `core.rs:194-211`, `runtime.rs:492`,
  `sealing.rs:129-143`.
