# Encrypted-chat sync wedge (0.4.12): report

Branch `cypher/e2e-sync-wedge`, from `origin/main` = `f791385f` (release 0.4.12).
Committed only: not pushed, no PR, no tag. Written 2026-12-11.

## Symptom (from the owner's devices)

`chat2: ACK persistence failed; retaining batch error=outbox invariant: ACK does
not name this document's queued batch` about twice a second, forever, plus
`backfilling over a row gap after=2`. Seen for an encrypted chat on a Linux host
(cursor stuck at 2, 64 rows queued) and on the owner's MacBook (354 queued, 1100+
errors in 16 min). Other chats on the same host were fine.

## Mechanism

### Confirmed by tests that fail on 0.4.12 code

1. **The loop.** An ACK for a queued batch whose `chat_outbox` row is gone fails in
   `DocsStore::write_doc` (`owner.as_deref() != Some(doc_id)`, `crates/sync/src/store.rs`),
   `acknowledge_durable` returns early (cursor not moved, batch kept),
   `handle_frame` returns `false`, the session ends, the client redials, resends the
   head batch, gets the same ACK, fails again. Because the session had joined, the
   backoff went back to 250 ms each time, so the loop never slowed down.
   Shown by `an_ack_whose_outbox_row_is_gone_neither_redials_nor_stops_the_chat`
   (0.4.12: `disconnects` 1, expected 0).
2. **Two clients over one outbox, during a room switch.** The engine's join loop
   (`crates/engine/src/host/doc_host/chat2_sync.rs`) switches rooms with
   `lock(&handle.chat2).take()` and then `continue 'dial`. That drops the old
   `ChatClient`, and the new client loads the outbox right away. But `Drop for ChatClient`
   only aborts the **actor** task. The HTTPS sync cycles that the actor started
   (`spawn_http_sync`, a separate `tokio::spawn` holding `Arc<Shared>` and the sink)
   **keep running after the client is gone**. Such a cycle got the `chat2` ACK for
   batch B0 and retired B0's row. The new `e2e1` client had already loaded B0, so its
   own ACK for B0 then failed forever.
   - Sync level: `a_room_switch_hands_the_outbox_to_the_new_client_only_after_the_old_one_stopped`
     (0.4.12: `disconnects` 1).
   - Engine level, through the in-process Edge (a real conversion: requested → keyed →
     seeded → switched): `e2e::conversion::a_room_switch_with_a_push_in_flight_keeps_the_chat_syncing`.
     On 0.4.12 it fails with `timed out waiting for B reads what A wrote after the switch`,
     and the engine log has the production signature: `ACK persistence failed; retaining
     batch error=outbox invariant: ACK does not name this document's queued batch` every
     ~255 ms (no network latency in the rig), `backfilling over a row gap after=0`, and
     `row gap detected; holding cursor seq=3 cursor=0`.
3. **What a wedged chat still does and what it doesn't.** This was measured with a
   temporary characterization test on 0.4.12 code, using the same rig. The test was
   not committed. Result: 48 ACK failures in ~10 s, and:
   - the wedged host **did apply** the other device's new row,
   - its own later write **never reached** the other device,
   - its outbox kept one row.

   Incoming rows still arrive, because every reconnect's backfill calls `apply_row`,
   which imports even while the cursor is held at a gap. What is stuck:
   - everything the wedged device writes (the queue sends only its head),
   - the persisted cursor,
   - HTTPS pulls (the cycle aborted at the failing ACK, before its pull).
4. **A restart drains a wedged store.** `a_store_wedged_by_0_4_12_drains_on_the_next_start`
   builds the wedged state: the head batch's row is gone, b1..b3 are queued, the cursor
   is stuck at 2, and the owner's answer is on the server. It passes on 0.4.12 code and
   on the fix. A fresh client never had the head batch in memory, so it pushes b1..b3
   and applies the answer.

### Only inferred

- **Which path created the two clients on the owner's devices.** No batch ids are logged.
  In 0.4.12 these paths drop a client while its HTTPS cycle can still run:
  - the conversion's switch (registry change or `recheck_room`),
  - the stub signal (`stats().stubbed`),
  - the credential-removal branch,
  - `disconnect_edge`.

  Separately, **eviction never stopped the client at all**: `cache.rs` took the room slot
  but not `handle.chat2`. A holder that kept an evicted handle alive therefore kept its
  client running beside a reopened handle's new client. That happens for any chat, not
  only encrypted ones, and is fixed here too.
- **How a chat that was born encrypted goes through `chat2` first.** On its host, the row
  exists before the doc opens, so `chat_room()` picks `e2e1` from the start. A device that
  opens the doc before the chat's registry row (with its `e2e`) has arrived would dial
  `chat2` first, then switch. I did not reproduce that ordering. If it happens, that
  device's first pushes would also go to `chat2` in plaintext until the stub lands.
  **Not examined further; worth a look.**
- **Why the owner's answers "never arrived".** In the reproduction the wedged device still
  applies incoming rows. The more likely reading is the outgoing direction:
  - if the owner answered on the wedged MacBook (354 queued), those answers sat in the
    MacBook's queue;
  - or the host's own resolution of the card never left the host.
- The production cadence of ~2/s: 250 ms backoff plus a real round trip, consistent with
  the rig's ~4/s without latency.

## The fix

The Rust fix is in commit `4a33a56a`. It is general; none of it is specific to encrypted
chats or to the switch.

- **One live client per document's outbox, enforced.** New `cypher_sync::OutboxLeases`
  (`crates/sync/src/outbox_lease.rs`), one registry per `DocsStore` (`outbox_leases()`).
  How it works:
  - A client takes its document's lease **before** `load_outbox`.
  - The actor and every HTTPS cycle hold a clone of the lease, so it is released only
    when all tasks of that client are gone.
  - A second client of the same document waits for it, and logs
    `chat2: waiting for this chat's previous client to stop before taking its outbox`.
    The engine test's fixed run shows this line at the switch.
  - Sinks opt in with `ChatDocSink::outbox_owner`. The engine's `EngineChatSink` does.
- **An HTTPS cycle is part of its client.** It stops when the client is shut down or
  dropped (the closed `shutdown` watch).
- **Retiring a batch whose row is gone is success.** `write_doc` stores content and cursor
  and deletes nothing. Only a batch id queued under **another** document is refused
  (`StoreError::ForeignBatch`), with nothing written and that row kept.
- **A retire failure never ends the session or holds the cursor** (`AckError`). The ACK
  proves the room has the batch, so the in-memory cursor moves either way.
  - `Retry` (a local write failed): the batch stays queued with its outbox row, and the
    head is pushed again on a 1 s → 30 s backoff (`Shared::ack_retry`).
  - `Foreign`: the batch leaves the queue.
  - On a failed retire, the HTTPS cycle stops pushing but still pulls.
- **Backoff**, the known `actor.rs` issue. It **was in the path**: every redial of a wedged
  chat was a successful dial, so `notify_online` woke every chat client that was waiting
  out a backoff and reset it to 250 ms.
  - Now a sibling's dial success only cuts short a wait that followed **this client's own
    dial failure**, and does not reset the backoff (`Waited::Online`).
  - A joined session resets the backoff only if it stayed up 30 s (`HEALTHY_SESSION`).
    Before, a fault that repeats on every join redialed every 250 ms forever.
  - **Not changed:** the registry client (`crates/sync/src/registry/actor.rs:70`, `:331`)
    has the same sibling-wake-resets-backoff pattern.
- **Engine.** Eviction (`cache.rs`) and `purge_chat` now stop the handle's client as well.
  Otherwise a reopen's client would wait on the lease for as long as anyone held the old
  handle.

### iOS (`87dca9f3`)

iOS **does not need the wedge fix**:
- `ChatRoomClient`'s queue is in memory, per client, and never shared;
- there is no persisted outbox and no ACK write that can fail;
- an ACK only removes the batch from the client's own queue;
- socket frames from a stopped client are dropped by the generation check.

It **did** have the same root-cause shape, a stopped client's HTTPS cycle outliving it:
- `pullSync()` checked `life.closed` only on entry;
- `SessionStore.enter(room:)` had already moved the cursor and ledger to `e2e1`;
- so a `chat2` push answer arriving later could advance the **e2e1** cursor (skipping an
  e2e1 row) or note the seq in the e2e1 ledger.

Every network await in `pullSync` is now followed by a `closed` check.
`ChatRoomCatchUpTests.testAStoppedClientsHttpsAnswerLeavesTheNextRoomsCursorAlone` fails
on the old code (`("1") is not equal to ("0") - a stopped client's ACK moved the next
room's cursor`) and passes with the fix.

## Commits

| sha | subject |
| --- | --- |
| `4a33a56a` | chat2: one client per outbox; an already-retired batch no longer wedges a chat |
| `87dca9f3` | iOS: a stopped chat room client's HTTPS answer leaves the next room alone |
| (this file) | docs: e2e sync wedge report |

## Gates

| gate | result | where |
| --- | --- | --- |
| `cargo test -p cypher-sync` | lib 89 passed / 0 failed; shipped_decoders 4/0; registry_edge 2 ignored | sandbox |
| `cargo test -p cypher-sync --all-features` | lib 89/0; registry_client 12/0; registry_transport 11/0; shipped_decoders 4/0 | sandbox |
| engine lib (`cypher_engine` unittests) | 533 passed / 0 failed / 2 ignored | sandbox |
| engine `it` (437 tests) | 426 passed, 6 failed, 5 ignored in the sandbox. The 6 were pty, terminal and git-diff tests (`repos::repos_diffs_terminals::{open_terminal_expands_a_project_less_chats_tilde_cwd, rpc_terminals_open_in_the_chat_checkout, terminal_e2e_replay_live_resize_exit, terminal_guards_input_size_and_cwd, diff_sync_publishes_and_updates_chat_branch}`, `sync::device_routing::terminal_stream_proxies_over_the_relay`). | sandbox |
| the 6 above, rerun | all pass (the filter ran 26 tests, 26 passed) | **outside the sandbox** |
| e2e tests | in the `it` run above; the `e2e::conversion` tests including the new one were repeated 10×: 10/10 | sandbox |
| new sync tests (`ack_wedge`, `outbox_lease`, `store::`) | repeated 30×: 30/30 | sandbox |
| `cargo fmt --all -- --check` | clean | sandbox |
| `cargo clippy -p cypher-sync -p cypher-engine --all-targets --all-features -- -D warnings` | clean | sandbox |
| workspace-wide clippy | **not run** (only the touched crates; `cypher-sync`'s other dependents were not built) | — |
| iOS `CypherTests` (simulator created by this session, by UDID, deleted afterwards) | 887 executed. One failing test: `NavigationChromeTests.testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop` ("Timed out waiting for the navigation to settle", a UIKit animation test that never touches `ChatRoomClient`). Run alone it **passed**. Not fixed here; listed as open. | **outside the sandbox** (xcodebuild) |
| `swift-format lint --strict` on the two changed Swift files | clean | sandbox |

Failures recorded before the fix:
- sync: 4 of the 5 new `ack_wedge` tests fail on 0.4.12 code. The upgrade-heal test
  passes there, as expected.
- engine: the new `it` test fails, with the production log signature.
- iOS: the new test fails.

## How existing wedged chats heal

No manual step and no migration. Upgrading restarts the engine. The new client loads the
outbox, which no longer contains the already-retired head batch, pushes the rows behind
it and catches up. `a_store_wedged_by_0_4_12_drains_on_the_next_start` covers this, and
also shows that a plain restart on 0.4.12 drains it. Until the upgrade, a restart is a
workaround, but the next room switch can wedge the chat again.

## Releases needed

- **Desktop (macOS) and Linux engine**: yes, for `cypher-sync` and `cypher-engine`. This
  release is the wedge fix.
- **iOS build**: for the stale-cursor guard only. The wedge never existed on iOS.
- No Edge/Worker, Runtime or protocol-vector change.

## Open

- The registry client's sibling-wake-resets-backoff (see above).
- The possible plaintext-first dial of a born-encrypted chat on a device that opens it
  before its row arrives (inferred, unverified).
- The iOS `NavigationChromeTests` timing failure under full-suite load.
- `ChatClient::connect_*` waits for the lease without its own deadline. The engine's join
  has a 60 s timeout around it, so a client that never stops surfaces as
  `chat2 join timed out; retrying` rather than as a silent second client.

## What the brief got wrong

- **"The old client receives the ACK for batch B0 and deletes its row."** The old
  client's *actor* does not: it is aborted when the host drops the client, and its socket
  closes with it. The ACK is taken by the old client's **HTTPS sync task**, which
  `Drop for ChatClient` never stopped. The fix has to cover that task, not only "stop the
  actor".
- **"While wedged the host NEVER applies rows from other devices."** False in the
  reproduction. The wedged host applied the other device's row on its next reconnect's
  backfill. What never moved was everything the wedged device *wrote*, its persisted
  cursor, and HTTPS pulls. The dead Needs you card is better explained by the outgoing
  side (see "Only inferred").
- **"The next new encrypted chat hits it again."** No 0.4.12 path was found that moves a
  chat *born* encrypted from `chat2` to `e2e1` on its host: its row exists before its doc
  opens, so it dials `e2e1` first. The paths that do switch:
  - a **conversion**,
  - a **stub**,
  - a device that opens the doc before the chat's row has arrived (inferred).
- **"Restarting the app ... probably drains it (inferred)."** Confirmed on a constructed
  wedged store (sync level), not on a copy of a real one.
- **Line references:** the brief's line numbers were approximate, and close:
  - `chat_client.rs:761-775` restore;
  - `store.rs:316-324` owner check;
  - `chat_client.rs:502-533` `acknowledge_durable`.

  The room switch is in `crates/engine/src/host/doc_host/chat2_sync.rs`, not in
  `chat2_host.rs` or `e2e/`. `chat2_host.rs` only holds the sink.
