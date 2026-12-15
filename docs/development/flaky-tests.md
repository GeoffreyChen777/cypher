# Flaky tests: census, causes and the fix list

Written 2026-12-06 as step 1 of the "No more flaky tests" plan. Steps 2 (Rust,
desktop, Edge, scripts) and 3 (iOS, including the diff renderer) work from the
[fix list](#v-fix-list); step 4 adds the [guards](#guards-step-4); step 5 proves
the result on dispatched CI runs. The rule for every item: fix the cause, never
hide it with retries, quarantine or a longer timeout alone.

Steps 1–3 ran on branch `cypher/no-flakes` (2026-12-06/07). The continuation
on `cypher/no-flakes-2` (2026-12-14: main merged in, the flakes found since,
the CI guard and the soak) is in
[Step 2c, 4 and 5](#step-2c-4-and-5-2026-12-14-cypherno-flakes-2); where it
supersedes an item below, the item says so.

The raw data (every run, the jobs of every attempt, the logs of every failed job,
the classified CSV and the pattern audits) is regenerated under `target/flakes/`
and not committed.

## Census

Source: `gh run list --workflow CI` (all branches and events) plus
`actions/runs/<id>/attempts/<n>/jobs` for **every attempt**, so attempt-1 failures
hidden by a green rerun are counted. Logs of failed jobs from
`actions/jobs/<id>/logs` (105 of 106 still available; one from September has
expired).

| | all history (2026-09-05 → 12-06) | since PR #67 (2026-11-20 16:25 UTC) |
|---|---|---|
| CI runs | 438 | 97 (main pushes: 47) |
| run attempts | 485 | 112 |
| runs ending failed | 52 | 12 (main: 5) |
| runs that needed a rerun | 41 | 14 (main: 4) |
| failed job attempts | 106 | 23 |
| (a) flake | 45 | **17** |
| (b) real break, fixed by a later commit | 6 | 4 |
| (c) infrastructure | 16 | 0 failed (+4 macOS jobs cancelled unstarted, below) |
| (d) lint / format / doc links | 14 | 2 |
| (e) cancelled / superseded | 11 | 0 |
| (u) old, single occurrence, not re-verified | 14 | 0 |

The orchestrator's numbers (97 runs, 12 failed, 14 reruns; main 47 / 5 / 4) are
correct. What they mean:

- **Since PR #67, every one of the 14 reruns but two was caused by a flake**
  (12 runs); the other two were a rerun of a green run (47570000558) and one
  after macOS runners never started (45195375390).
- Of the 12 failed runs: 4 flakes (45227072662, 45028840232, 45597164312,
  47562600038), 4 real breaks (47553162973, 47560504468, 46349813595,
  45411476908), 2 doc-link failures (45306194707, 45219284140), 2 runs whose
  macOS jobs were cancelled after exactly 15 minutes without a step starting
  (45653437110, 45201095262: runner capacity).
- On main: 2 of 5 failed runs and all 4 reruns were flakes; 2 were the macOS
  runner, 1 the #100+#101 combination break.
- Per job since PR #67: **Test (iOS) failed 10 of 76 attempts (13 %), every one
  a flake**; Test (Linux) failed 9 of 96 (7 flakes, 2 real); Test (macOS),
  Lint, Build, Edge never failed on a test.

Wall time per job since PR #67 (successful attempts; the "before" for step 5):

| job | n | median | p90 | max |
|---|---|---|---|---|
| Test (iOS) | 66 | 12.3 min | 16.1 | 20.5 |
| Test (macOS) | 92 | 5.2 | 8.2 | 11.7 |
| Lint (macOS) | 94 | 3.8 | 6.2 | 7.9 |
| Build (Linux) | 96 | 2.9 | 3.6 | 4.4 |
| Test (Linux) | 87 | 2.7 | 4.3 | 6.0 |
| Scripts and workflows | 107 | 1.6 | 2.1 | 2.7 |
| Lint (Linux) | 111 | 1.3 | 1.6 | 1.9 |
| Edge | 111 | 0.6 | 0.7 | 0.8 |

## (i) Why are the tests always flaky?

Ranked by the flaky job attempts each cause explains (45 in all history, 17 since
PR #67). Mechanisms marked *confirmed* were proven by an injected interleaving or
by reading the exact CI values against the code; *suspected* ones are step 2/3's
first task to prove.

1. **Product check-then-act races: a read, an `await`, then a write that assumes
   the read still holds** (18 of 45; 3 of 17 since PR #67). Each was a real bug a
   user could hit, showing up first as a flaky test:
   `delete_routine…` (7×, a run's write revived a deleted routine's chat, fixed
   in PR #67), `a_failed_subagent_task…` (7×, `hold_done` read the verdict before
   checking for a later round, fixed in PR #67), and `titling_e2e…` (4×, still
   open, see [F2-1](#step-2--rust-desktop-edge-scripts)): titling fires **twice**
   per first run (`session/engine.rs:1352` at dispatch and
   `session/engine/run_task.rs:1163` at Done), each a detached task whose re-check
   of "still untitled" and `rename_chat` are separate operations, so a late
   generator overwrites the user's rename (CI: `left: "Fix Login Flow"`,
   `right: "My Custom Name"`). The tests were right; the product was wrong.
2. **Tests that wait for a proxy of the condition, or assume an order the system
   does not promise** (9 of 17 since PR #67): `testCommentTakesTheSelectedCode…`
   (4× since its "fix"; waits for the worker's *cache* to hold the file, a proxy
   for "the highlighted rows are mounted"; the rows are then replaced under the
   selection and the quote loses its last line, the exact CI value
   `let value3…\nlet value4 = 4\n`), `cancelling_before_the_switch…` (3×, B
   cancelled before it had the row; fixed properly by `70aa28ea` with an injected
   registry delay), `a_plans_time_limit…` (1×, waited for the steer, then asserted
   `warnedAt`, which the host writes just after; fixed by `28bfd8f0`),
   `testSourceVirtualization…` (1×, `eventually` saw the anchor in place, the
   next read 31 lines later: the reflow was still moving it).
3. **UI tests that drive animated SwiftUI navigation and poll UIKit state**
   (4 of 17): `NavigationChromeTests.testSessionTitlesStayOutOfBackButtonGroup…`
   times out after 30 s waiting for the pop to settle (line 73, every time the
   pop right after an animated push). *Suspected*: the `removeLast()` issued the
   moment UIKit reports no `transitionCoordinator` is lost because SwiftUI's
   NavigationStack has not yet reconciled the push. No failure message says what
   state it was in, so the mechanism is unproven.
4. **Wall-clock budgets on a loaded runner** (2 of 45, 1 since PR #67, plus the
   hidden cost of many more): `testACutOffCheckpointDownload…` ("the first load
   never gave up", a 10 s `eventually` around a giving-up that runs partly on real
   time, after a fixed 100 ms sleep), `testLargeDiffVirtualizes…` ("Worker did not
   produce the highlighted diff": the renderer's own 8 s highlight deadline in
   `apps/ios/DiffRenderer/src/renderer.mjs:450`, a product timer reached by tests).
5. **Hidden global state: time of day, process env** (1 failure + 2 cancelled
   runs): `session::titles::…device_choice_updates_live…` was the 03:00 nightly
   memory pass (fixed by `Memory::hold_nightly_passes` in PR #67); the same class
   is still latent in tests that set process env in a shared test binary (audit
   below).
6. **The process let flakes live** (explains why the count does not fall):
   - Fixes were verified by one green run. `testCommentTakesTheSelectedCode…` was
     "fixed" three times (PR #21 2026-10-26, `6b588be2`, PR #67 2026-11-20) and
     failed 4 more times after the last; each fix narrowed the window.
   - Reruns are free and normal: 12 of 14 reruns since PR #67 were flakes and the
     PRs merged on the green rerun, so nothing forced a root cause.
   - `d885bacd` (2026-11-22) deleted three iOS UI tests that "fail or flake on
     unchanged main", one of them a 2-second wait that missed the "Copied" state:
     the flake was removed, not fixed. The iOS UI tests (`CypherUITests`) do not
     run in CI at all.
   - Failure messages lack the state at timeout ("Timed out waiting for the
     navigation to settle", "timed out waiting for A sees the cancel"), so a CI
     flake cannot be diagnosed from its log and gets rerun instead.

## (ii) Every flake

`a` = flake by the census rule (same sha passed elsewhere, or the next change was
test-only). Run ids are `run/attempt`.

| test | platform | count | first → last | cause class | product or test | previous fix → held? | status |
|---|---|---|---|---|---|---|---|
| `WorkspaceDiffWebTests.testCommentTakesTheSelectedCodeWithoutLineNumbers` | iOS | 5 (4 after PR #67) | 2026-11-20 → **2026-12-06** | proxy wait; rows replaced under a selection | **both**: the test selects before the rows settle; the product quote is the DOM selection text, so a user selecting while highlighting lands loses lines | PR #21, `6b588be2`, PR #67 (wait for `cachedFiles`) → **no** | open → F3-1 |
| `NavigationChromeTests.testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop` | iOS | 4 | 2026-11-21 → **2026-12-05** | animated navigation, UIKit proxy | test (suspected) | PR #67 → **no** | open → F3-2 |
| `turns::uploads_and_titles::titling_e2e_names_chat_and_renames_worktree_branch` | Rust (Linux) | 4 | 2026-09-21 → 2026-11-24 | product check-then-act, two generators | **product** | none (an earlier wait for the branch rename only) | open → F2-1 |
| `e2e::conversion::cancelling_before_the_switch_leaves_the_chat_plaintext_and_e2e1_empty` | Rust (Linux) | 3 | 2026-11-30 → 2026-12-05 | ordering assumption | test (product behaviour accepted: a device cancels only what it shows) | `70aa28ea` with injected-latency regression → yes (12 Linux runs since) | fixed |
| `bots::work::a_plans_time_limit_models_and_limits_follow_the_owners_settings` | Rust (Linux) | 1 | 2026-11-25 | proxy wait | test | `28bfd8f0` → yes (41 runs) | fixed; same pattern elsewhere → F2-3 |
| `WorkspaceDiffWebTests.testSourceVirtualizationPreservesReadingPositionAndTreatsMarkupAsText` | iOS | 1 | 2026-11-29 | check-then-read on a moving value | both (the anchor moves after it was held: a visible jump) | none | open → F3-3 |
| `ChatRoomCatchUpTests.testACutOffCheckpointDownloadResumesWhereItStopped` | iOS | 1 | 2026-11-26 | wall clock + fixed sleep | test (suspected) | none | open → F3-4 |
| `WorkspaceDiffWebTests.testLargeDiffVirtualizesRowsAndCleansUpBeforeNextFile` | iOS | 1 | 2026-11-20 | product 8 s deadline | test drives a product wall-clock deadline | PR #67 (wait for highlight) → yes so far | F3-5 (deadline injectable) |
| `delete_routine_removes_it_and_its_sessions` | Rust | 7 | 2026-11-17 → 11-20 | product check-then-act | product | PR #67 `2f2be571` → yes (0 since) | fixed; known gaps (queued run, delete on a non-host) → F2-6 |
| `context_recovery::a_failed_subagent_task_restarts_and_its_parent_gets_the_retry` | Rust | 7 | 2026-10-24 → 11-19 | product check-then-act | product | PR #67 → yes | fixed |
| `a_parent_between_turns_still_gets_the_question` | Rust | 3 | 2026-10-19 → 10-25 | old, not re-traced | ? | renamed/refactored since; 0 failures in 6 weeks | watch |
| `every_round_records_what_it_changed` | Rust | 2 | 2026-10-14 → 10-27 | old | ? | PR #24 "fix-turn-changes-flake" (2026-10-27) → 0 failures since | fixed |
| `interrupt_unblocks_a_run_awaiting_input` | Rust | 2 | 2026-09-15 → 10-08 | old | ? | 0 since 10-08 | watch |
| `non_image_files_upload_seal_and_reach_the_agent` | Rust | 2 | 2026-09-24 → 10-03 | old | ? | 0 since 10-03 | watch |
| `session::titles::tests::device_choice_updates_live_and_failure_never_changes_model` | Rust | 1 (+2 cancelled) | 2026-11-11 → 11-17 | time of day (nightly pass) | test fixture | PR #47 / #67 `hold_nightly_passes` → yes | fixed |
| `the_session_shows_the_recovery_under_way_until_the_resend` | Rust | 1 | 2026-10-17 | old | ? | — | watch |
| `command_signatures::a_chat_without_records_runs_at_most_workspace_write` | Rust | 1 | 2026-11-10 | product (non-atomic write) | product | `b42a2e18` → yes | fixed |

14 further failed job attempts from before 2026-11-20 are single occurrences in
the old job layout (Edge vitest in September, `test-linux-cli.py`, early Rust
names); they are class `u` in `target/flakes/classified.csv`, none has recurred.
Infrastructure (c): `apt-get` exit 100 (7 job attempts, 2026-11-10/11), the
Docker installer container exit 125 (8, October), `actionlint` download 504 (1),
and since PR #67 four macOS jobs cancelled after exactly 15 minutes with no step
started (runs 45195375390, 45201095262 ×2, 45653437110).

## (iii) Pattern audit

Counts are matching lines; full file:line lists in `target/flakes/audit-*.txt`.

| pattern | where | count | worst offenders |
|---|---|---|---|
| fixed sleeps in Rust tests | `crates/**/tests/**`, `**/tests.rs` | 168 (+11 in inline `#[cfg(test)]` modules) | `engine/src/device_trust/tests.rs` 17, `sync/src/chat_client/tests.rs` 9, `engine/tests/it/turns/turn_quiesce.rs` 9, `sync/tests/registry_transport.rs` 8, `rpc/tests/device_room.rs` 7, `engine/tests/it/bots/work.rs` 7, `bots/network.rs` 6 |
| sleep-then-assert-absence (a sleep followed by "nothing happened") | e.g. `turns/uploads_and_titles.rs:257` (400 ms, the titling test), `bots/network.rs:986-1032`, `bots/work.rs:754/1157/1464/1543` | most of the above | these pass falsely on a slow runner and fail when the late event arrives after the sleep |
| fixed sleeps in Swift unit tests | `apps/ios/CypherTests` | 30 | `WorkspaceDiffWebTests.swift` 11 (incl. the `Fixture.wait` poll and the 20 ms `eventually` loop), `NotificationNavigationTests.swift` 7 (1200/800/600/400 ms layout waits), `TestSupport+RoomSockets.swift` 4, `ComposerDraftTests.swift` 2 |
| fixed sleeps in Swift UI tests | `apps/ios/CypherUITests` (not in CI) | 19 | `ScreenshotRigUITests.swift`, `WorkspaceBrowserUITests.swift` |
| `setTimeout`/sleep in JS tests | `pi-runtime/**/*.test.mjs` | 49 | `claude-driver/phase2b.test.mjs` 8, `tools/subagent.test.mjs` 6, `claude-driver/outbox.test.mjs` 6, `extensions/cypher-permissions.test.mjs` 5 |
| | `apps/edge` tests | 5 | one per workerd suite (`e2e-support.ts`, `device-room`, `trust-room`, `trust-e2e`, `e2e-chat-room`) |
| | `apps/ios/DiffRenderer` tests | 0 | |
| wall-clock budgets reached by tests | product code | diff renderer 8 s highlight deadline (`renderer.mjs:450`) and 8 s worker init (`:307`); `WorkspaceDiffWebView.renderDeadline`; `MermaidRenderer.renderDeadline` 15 s; RoomSockets `eventually` 10 s (`TestSupport+RoomSockets.swift:166`); Rust `WAIT_BUDGET` 30 s (a bound, fine) | 603 `Duration::from_secs`/`timeout`/`deadline` lines in Rust product code: most are bounds, the ones tests cross are listed in F2-4 |
| process env / cwd changed by tests | Rust | 11 lines in 3 files | `engine/src/git/github/tests.rs:561-576` (`CYPHER_GITHUB_CLIENT_ID` in the shared engine lib test binary), `env/src/lib.rs:152` (a `set` helper, one key per test), `harness/tests/shell_env_resolution.rs:45-49` (single-test binary: safe) |
| | Swift | 0 | |
| real network ports | Rust | 72 lines | `net/src/dial/tests.rs`, `engine/src/mcp/login.rs`, `rpc` device-room, `sync/tests/registry_edge.rs`, `engine/tests/it/sync/*`: mostly `bind("127.0.0.1:0")` (ephemeral, safe); check fixed ports in F2-5 |
| fixed on-disk paths | Rust + Swift tests | 262 lines mentioning `temp_dir()`/`/tmp` | most are `tempfile` dirs; F2-5 lists the fixed names |
| hand-rolled rigs / waits bypassing `support::test_engine` / `wait_for` | Rust | 28 `rig`/`assemble` fns, 23 local `wait_*` helpers | `rpc/tests/device_room.rs:341`, `sync/tests/{registry_client,registry_edge,registry_transport}.rs`, `engine/tests/it/sync/auth.rs:224`, `repos/diff_sync_churn.rs`, `bots/routines.rs:1172`, `bots/memory.rs:1547` |
| | Swift | 14 local `eventually`/`wait*`/`settle` | `WorkspaceDiffWebTests.swift:37` (own 20 ms poll), `TestSupport+RoomSockets.swift:166` (10 s), `NavigationChromeTests.swift` `settle` |
| animation in unit tests | `apps/ios/CypherTests` | 21 lines (`withAnimation`, `transitionCoordinator`, `animated: true`) | `NavigationChromeTests.swift`, `NotificationNavigationTests.swift` |

## (iv) CI configuration

- **No retries anywhere**: no `-retry-tests-on-failure`, no `-test-iterations`,
  no nextest. Keep it that way; reruns happen by hand instead (above).
- **Rust**: `scripts/check.sh` `stage_rust_test` runs one `cargo test` over the
  headless crates without `--no-fail-fast`, so the first failing test binary stops
  the job and every later crate is unreported; a flake hides real failures
  behind it. Test threads are cargo's default (the runner's cores).
- **iOS**: `scripts/ci/ios-unit-tests.sh` runs `xcodebuild … -only-testing:CypherTests
  test` on whichever iPhone simulator is available (first, preferring a shut-down
  one), cold every run (no boot wait, no erase); the `Cypher` scheme is not
  parallelized. `CypherUITests` never run in CI.
- **Timeouts**: job `timeout-minutes` 45 (Linux, iOS), 60 (macOS). The macOS jobs
  that were cancelled at exactly 15 min never started a step: a queue/capacity
  cancel, not a job timeout.
- **Concurrency**: `cancel-in-progress` only for pull requests; superseded PR runs
  are class (e).
- **Changed areas** (`scripts/ci/changed_areas.py`): `pull_request` = the PR's
  whole diff, `push` = `before..HEAD`; any other event (including
  `workflow_dispatch`) cannot tell its files, `changed_in_ci` returns `None` and
  `areas(None)` turns every area on, so **a dispatched run runs every job,
  including Test (iOS)**, as step 5 needs. Consequence of path filtering: Test
  (iOS) ran on 76 of 112 attempts since PR #67, so iOS flakes appear only on
  iOS-touching PRs and on main pushes after them.

## (v) Fix list

Every item: prove the mechanism first (inject a delay or a step at the suspected
point behind a test-only hook, see the failure reproduce deterministically), fix
the cause, keep the injected interleaving as the regression test, then run the
affected suite repeatedly (Rust: `--test it <area>` 50×; iOS: the class 20×
with `-test-iterations` locally only, never in CI).

### Step 2 — Rust, desktop, Edge, scripts

- **F2-1 Auto-title overwrites a user's rename (product race).** Cause: two
  detached generators per first run (`crates/engine/src/session/engine.rs:1352`,
  `crates/engine/src/session/engine/run_task.rs:1163`); `TitleService::generate`
  (`crates/engine/src/session/titles.rs:85-156`) re-checks "untitled" and then
  writes in separate operations. Fix: write the title with a conditional mutate
  (`rename_chat_if_untitled` inside one `workspace.mutate`), and run one generator
  per chat at a time (an in-flight set; the Done-time call only retries a failed
  one). Regression: a test-only pause between the re-check and the write, a user
  rename in the pause, assert the rename survives. Replace the test's 400 ms
  `sleep` (`crates/engine/tests/it/turns/uploads_and_titles.rs:257`) with a wait
  for the second run's titling to have finished (an event or counter), not a
  sleep. Prove: before, the injected pause fails 100 %; after, passes.

  *Fix & evidence (step 2).* The title is written by
  `WorkspaceHost::rename_chat_if_untitled` (check and write in one registry
  mutation), and the worktree branch is renamed only after that write won, so
  the branch follows the title the chat really has. `TitleGenerator` keeps one
  generation per chat in flight (`InFlight` claim, released on drop); a second
  trigger while one runs is a no-op, a later one (the Done-time retry) runs.
  `settled_calls()` counts finished `maybe_generate` calls; the e2e test waits
  for all four triggers of its two runs to settle instead of sleeping 400 ms.
  Regression `session::titles::tests::a_rename_between_the_check_and_the_write_wins`
  (a `cfg(test)` hook pauses the titler between its re-check and its write; the
  user renames in the pause): without the fix it failed 1/1 with the CI value
  (`left: Some("Chosen Model Title")`, `right: Some("My Custom Name")`); with
  it, passes. `one_generation_per_chat_at_a_time` covers the in-flight claim.
- **F2-2 Whole-row writes from stale reads.** Same class as F2-1 and as
  `delete_routine`: `WorkspaceHost::set_chat_activity`
  (`crates/engine/src/host/workspace_host/entities.rs:216-235`) reads the chat,
  edits it and `upsert_chat`s the whole row outside the mutate. Audit every
  `read(...)` → edit → `mutate(upsert…)` in `host/workspace_host/` and the bot
  stores, move the read into the mutate closure. Regression: one injected
  interleaving test for the shared helper.

  *Fix & evidence (step 2).* The audit of `host/workspace_host/` found two
  whole-row writers from a stale read (`set_chat_activity`, `set_chat_host`) and
  three check-absent-then-create writers (`promote_side_chat`,
  `create_fork_chat`, `claim_chat`). Bot work rows are read and written under
  `edit_work`'s rows lock, which every local writer goes through; the other
  bot stores were **not** audited in this step. The shared helper `WorkspaceHost::edit_chat` reads,
  edits and upserts in one `mutate`; the three creators check inside theirs.
  Regression `host::workspace_host::tests::a_row_edit_keeps_a_write_that_landed_before_it`
  (a `cfg(test)` hook renames the chat between the edit request and the edit):
  with the old read-then-write body it failed 1/1 (`left: None`,
  `right: Some("Named meanwhile")`); with the fix it passes. Commit `8ad40311`.
- **F2-3 Proxy waits in engine tests.** `28bfd8f0` fixed one; find the rest:
  every `wait_for(..)` followed by an `assert!` on a different field written by
  a later step. Rule: wait for the asserted condition itself. Also make
  `support::wait_for` failures print the last observed value (`wait_for_some`
  with a `Debug` probe), so a CI failure explains itself.

  *Fix & evidence (step 2).* Found by listing every `wait_for*` in
  `crates/engine/tests/it` followed within six lines by an `assert` on state
  read afresh (54 candidates), then reading the product's write order for each.
  Confirmed proxies, all converted to waits on the asserted condition: the bot
  host writes a work/approval row and *then* logs its activity
  (`bots/work/host.rs` settle/stop/level change, `bots/work.rs` approvals): 6
  asserts in `bots/work.rs` and `bots/work/plan_level.rs`; the network pull
  stores the question and *then* acknowledges the ask: 3 asserts in
  `bots/network.rs` — `a_push_room_is_pulled_on_nudges_not_every_minute`
  **failed this way in this step's own first full run** (`both acknowledged`,
  left 1, right 0); `turns/e2e.rs` status after an applied interrupt command
  and after a completed entry (2); `bots/routines.rs` the replaced manual
  session's removal (1); `turns/commands_table.rs` the stored level after the
  notice (1). Left as they were: asserts that something *still* holds (they
  are F2-4's class) and asserts written by the same write as the waited value.
  `support::wait_until`/`wait_eq` print the last value on timeout;
  `wait_for`/`wait_for_some` print how long they waited. Commit `66be0926`.

  **A product read-skew found by the stress runs.**
  `bots::work::a_work_thread_drives_its_sessions_through_commands` failed 1 of
  20: `wait_for_session` answered "finished its run." without the session's
  last answer. It read the transcript, then the status row, while the run
  writes its final entry before its final status; a run ending between the
  reads looked finished without its answer, so the coordinating agent lost the
  result. Fix: read the row first (`bots/work/coordinate.rs`). Regression
  `bots::work::a_session_ending_between_a_waits_reads_comes_with_its_answer`
  (a test seam pauses the wait after its first read; the question is answered
  and the run ends in the pause): old order 3/3 fail with the stress run's
  message; fixed 20/20 alone, 20/20 under load. One failure in an earlier
  20-run loop of that test was not reproduced in 115 later runs; its output
  was not kept. Probable cause (unproven): the test's own 10 s `timeout_s`
  used up by the injected pause on a loaded machine; the test now uses the
  default budget. Commit `5ee759dd`.

  **Open finding, not fixed:** `turns::goals::a_goal_survives_an_engine_restart`
  failed once under load (`a shutdown is not a stop`, left `"complete"`, right
  `"active"`). The test reads the goal right after the second engine starts
  and expects the cut-off continuation still pending, but that engine's boot
  recovery may already have run it to completion (its harness completes at
  once): a test that asserts a transient state (class 2). The product
  behaviour is right. Fix for step 4 or later: check "not a stop" before the
  second engine can act (the stored goal), or hold its continuation.
- **F2-4 Sleep-then-assert-absence.** Replace each "sleep N ms then assert nothing
  happened" in `crates/engine/tests/it/{turns/turn_quiesce,bots/work,bots/network,
  bots/routines}.rs`, `crates/sync/src/chat_client/tests*.rs`,
  `crates/sync/tests/registry_transport.rs`, `crates/engine/src/device_trust/tests.rs`
  with either a paused tokio clock (`tokio::time::pause` + `advance`, where the
  product timer is a tokio timer) or an explicit "processed up to X" barrier
  (wait until the engine has handled the later marker event, then assert the
  absence). Count before/after from `target/flakes/audit-rust-sleep-tests.txt`.

  *Status (step 2): not converted.* Step 2's time went to the product races
  (F2-1, F2-6, F2-2) and the proxy waits (F2-3); the only sleep removed is the
  titling test's 400 ms (F2-1). Every Rust test sleep that remains is listed,
  with its reason, in [Remaining test sleeps](#remaining-test-sleeps)
  below, for step 4's allowlist. *Step 2c:* nine converted, the rest held
  by the CI guard; see [F2-4 in step 2c](#f2-4-and-f2-7-sleeps-and-local-waits).
- **F2-5 Shared process state.** Move `CYPHER_GITHUB_CLIENT_ID` in
  `crates/engine/src/git/github/tests.rs:561-576` to an injected config (the
  engine lib tests share one process); check fixed ports and fixed temp names
  from `audit-ports.txt` / `audit-fixed-paths.txt` and make them ephemeral /
  `tempfile`.

  *Fix (step 2).* `GithubConfig::detect_with(lookup)`; the test injects its
  values, `detect()` reads the real environment. No `set_var`/`remove_var` is
  left in the engine (lib or `it`). Remaining process-env writers:
  `crates/env/src/lib.rs` tests (one key per test; Rust's `std::env` lock
  serialises them and the crate links no C code reading the environment) and
  `crates/harness/tests/shell_env_resolution.rs` (a single-test binary). Ports:
  every Rust test binds port 0; the one fixed port in the audit is the product's
  OAuth callback (`auth.rs:940`), which tests replace with port 0. Fixed temp
  names: the only real one was `cypher-reap-test-<pid>` in
  `crates/harness/src/claude/reap.rs` (now a `tempdir`); the other audit hits
  are string literals, never touched on disk. Commit `a233ce81`.
- **F2-6 Known open product gaps from PR #67.** `delete_routine`: a run queued
  but not started, and a delete issued on a non-host device; `RunLoop::finish`
  calls `remove_run` then an unguarded `set_status(final)` (a new run dispatched
  between them is marked Idle). Each: injected-interleaving test, then the fix.

  *Fix & evidence (step 2), `RunLoop::finish` only.* Each dispatch claims the
  chat's status row for its run (`Inner::status_owners`); a run's final status
  is written only while it still owns the row, checked under the `statuses`
  lock that the claim also takes. (Holding the runs lock across `set_status`
  would invert the existing runs → held → statuses lock order.) Regression
  `turns::run_handover::a_run_dispatched_while_the_last_one_finishes_keeps_its_status`
  (a test-only finish hook holds the first run between its removal and its
  final status while a second run is dispatched): with the ownership check
  disabled it failed 3/3 (`left: Some(Idle)`, `right: Some(Working)`); with
  it, 20/20 pass. Commit `a700eeb9`. **Not done in step 2:** the two
  `delete_routine` gaps (a queued run not yet started; a delete issued on a
  non-host device). *Step 2c:* both fixed, `23ab7ac8`; see
  [the delete_routine gaps](#the-delete_routine-gaps-product).
- **F2-7 Hand-rolled rigs and waits.** Fold the 23 local `wait_*` helpers and the
  `rig`/`assemble` fixtures that skip `support::test_engine` into the shared
  support (one budget, one diagnostic format, nightly-pass hold, interrupt-ends-
  stream). Custom `impl Harness` fixtures (session_forks, session_migration,
  device_routing, context_recovery) get the interrupt-ends-stream behaviour.

  *Status (step 2): not done.* `support` gained `wait_until`/`wait_eq` (one
  budget, the last value in the failure); the local helpers still exist and are
  marked "poll interval of a bounded wait loop" in the list below. *Step 2c:*
  still not done (see [F2-4 in step 2c](#f2-4-and-f2-7-sleeps-and-local-waits)).
- **F2-8 pi-runtime and Edge timers.** 49 `setTimeout`/sleeps in
  `pi-runtime/**/*.test.mjs` and 5 in `apps/edge/test/workerd/`: replace waits for
  "long enough" with awaiting the event or `node:test` mock timers
  (`mock.timers`) / vitest fake timers where the code under test owns the timer.

  *Fix & evidence (step 2).* Every audited site in the suites CI runs is
  converted; no wait in them depends on time passing any more.
  - Mechanism: `pi-runtime/test-support/waits.mjs` (not shipped: the packaging
    copies explicit paths). The fakes `bump()` at every boundary they own (a
    frame written, a prompt pushed, an engine call, a sidecar entry, an SDK
    message the driver has finished with — a "processed up to X" marker) and
    `until(check)` re-checks after each bump. "Nothing happened" asserts get a
    barrier: `drain()` (one event-loop turn, used only where the path has no
    timer or I/O of its own) or a later marker through the same channel. Edge:
    the same `until`/`bump` in `apps/edge/test/workerd/e2e-support.ts`, plus
    `watchedState` (the DO's `waitUntil` work, awaited).
  - pi-runtime: `claude-driver/outbox` (5 sites), `claude-driver/subagents` (4),
    `tools/subagent` (5), `claude-driver/phase2b` (7 + two `tick()`s),
    `tools/ask-user` (3), `claude-driver/driver` (3), `translation-reply` (1),
    `features/claude-one-off` (1), `tools/subagent-host` (2),
    `extensions/cypher-permissions` (2 waits + 3 child bodies). Product-owned
    timers run under `mock.timers`: the driver's interrupt fallback, the
    subagent host's run timeout and re-subscribe pause, the driver's 2 s
    background-group watch. Real processes are awaited by their own events:
    a killed job's death is the end of a named pipe it holds; a child's
    environment is read after its `spawn` event. Two latent races found in the
    tests themselves (not the product): the `/subagent-retry` test took the
    first new event for the retry's answer, which the failure's hand-over can
    precede; the background-kill test could kill the job before it had opened
    its pipe. No product race found: the sleeps covered fakes and timers, and
    `sendAndWait` registers for the reply before it queues the steer.
  - Edge: `device-room` (the superseded socket's close: wait until the room no
    longer lists it, then a host→client frame as the marker; and its 12
    `vi.waitFor`, whose 1 s default budget failed 1 of 20 runs under load,
    now wait on the sockets' frames and closes), `e2e-chat-room`
    (a fourth presence as the marker), `trust-e2e` (a `probe` on the trust-only
    socket as the marker), `trust-room` (its own poll loop gone; the retry
    test awaits the push's `waitUntil` instead of polling SQL).
    `hostSocketsReach` in `device-room` checks the room's `/status` once per
    round trip (no test socket sees the room drop a closed socket); a 10 s
    limit only names a count never reached.
  - Evidence: each converted pi-runtime file 20× in a row, 0 failures, with the
    machine at load average 14–86 (the Rust session building); the nine
    claude-driver/tools/features files as 4 parallel copies, green; the two
    process tests of `cypher-permissions` 20× by name (the file takes ~2 min)
    and the whole file once. `npm --prefix pi-runtime test`: 644/644. Edge: the
    four workerd files 20× as a set: first 2/20 failed at load ~80 (one
    `vi.waitFor` 1 s budget, one vitest 5 s per-test timeout), then, with
    `device-room`'s `vi.waitFor` converted, 0/20 and 3 parallel copies green;
    `npm --prefix apps/edge test` (456 unit + 140 workerd) and `typecheck`
    green; `node --check` on every changed `.mjs`.
  - Allowlist (step 4's starting list; it can only shrink):
    - `pi-runtime/test-support/waits.mjs:28`, `apps/edge/test/workerd/e2e-support.ts:45`:
      the failure limit of `until` (30 s / 10 s). It never decides a passing
      test, only how long a broken one takes to say what it waited for.
    - `pi-runtime/claude-driver/phase2b.test.mjs` (the background-job test):
      after the job's death, a mocked watch tick per event-loop turn until
      launchd/init has reaped the orphan (a zombie still answers `kill 0`);
      bounded by the same failure limit, no `setTimeout`.
    - `pi-runtime/provider-service.test.mjs:170,174`: a real Pi RPC process is
      re-asked for its catalog every 200 ms until its plugin answers (Pi's RPC
      has no "plugin loaded" event), with a 20 s failure limit. Skipped
      unless `PI_PACKAGE_DIR` is set (staged runs only).
    - Staged suites (not in CI; need a staged Runtime, not run here):
      failure limits at `pi-runtime/claude-driver/driver.staged.test.mjs:42`,
      `pi-runtime/mcp-login.staged.test.mjs:138`,
      `pi-runtime/extensions/cypher-permissions.staged.test.mjs:137`,
      `pi-runtime/extensions/cypher-subagents.staged.test.mjs:234`; and
      `cypher-subagents.staged.test.mjs:123/152`, the fake engine inside Pi's
      child process polling a file every 40 ms (files are its only channel to
      the test; no budget).
  - Not done: `pi-runtime/extensions/cypher-subagents.staged.test.mjs:350`, a
    300 ms "delivered once" wait, stays: it needs the staged Runtime to prove a
    barrier and none is available here. Also seen, outside this item's audit:
    `await tick()` (setImmediate) counting in `claude-driver/driver.test.mjs`
    (22) and `tools/subagent-host.test.mjs` (20) is turn-counting, not time,
    but brittle to any added await; Edge's `vi.waitFor` has a 1 s default
    budget (now gone from the workerd tests); and under this machine's load several Edge workerd tests
    (canary-dump, orphan-sweep, trust-room vectors) hit vitest's 5 s per-test
    timeout, differently on each run — CI's runners have not shown it, but it
    is the same kind of wall-clock budget.
- **F2-9 `cargo test` stops at the first failing binary.** Add `--no-fail-fast`
  to `stage_rust_test` (and `stage_macos_test`) in `scripts/check.sh`, so one
  flake cannot hide another failure. (Reporting only; no retry.)

  *Fix (step 2).* Done: `--no-fail-fast` on both `cargo test` lines; the stage
  still fails when any binary fails.

**Step 2 (Rust) stress runs**, 2026-12-07, on the Mac mini with an iOS build
and other sessions running beside them. The engine's `it` binary takes 392 s
inside the agent sandbox (where 9 pty/IPC/OAuth tests cannot run) and about
70 s outside it, so whole-binary runs were done outside it.

| what | runs | failures |
|---|---|---|
| `titling_e2e…` after F2-1 | 20 | 0 |
| `turns::run_handover` (F2-6), fixed / ownership check disabled | 20 / 3 | 0 / 3 |
| touched areas (`bots::work`, `bots::routines`, `bots::network`, `turns::e2e`, `turns::commands_table`, `turns::uploads_and_titles`, `turns::run_handover`; 81 tests), default threads | 20 | 1: the `wait_for_session` read-skew, fixed after (`5ee759dd`) |
| the same, `--test-threads=2`, run concurrently with the line above as load | 20 | 0 |
| `a_session_ending_between_a_waits_reads…`, fixed / old read order | 20 + 20 under load / 3 | 0 / 3 (1 unexplained in an earlier loop, see F2-3) |
| `bots::work` after the read-skew fix | 20 | 0 |
| `bots::`/`turns::`/`sessions::` subsets run as load beside those loops | 8 | 1: `a_goal_survives_an_engine_restart`, open (see F2-3) |
| whole `it` binary (437 tests), outside the sandbox, final tree (`5ee759dd`), default threads | 20 | **4**, four different tests, below |
| engine lib (532) + harness lib (118), once | 1 | 0 |

**Open findings from the 20 whole-binary runs (not fixed; step 2 ran out of
time).** Each failed once in 20; none is in the census above, so CI has not
yet hit them or they hid behind other failures:

- `turns::command_signatures::the_host_runs_only_commands_device_trust_accepts`
  (`command_signatures.rs:210`): the host's own queued, signed command resolved
  `Rejected` instead of `Applied`. Not analysed; first suspect: the trust
  state the signature is checked against is not settled yet when the command
  is applied (a product check-then-act, class 1).
- `bots::topics::hard_size_rolls_at_turn_end`: "timed out after 30 s waiting
  for the turn runs" (`topics.rs:552`): the held turn never showed Working.
  Not analysed.
- `bots::work::an_approved_plan_runs_in_its_own_thread_from_a_brief`
  (`work.rs:400`): the thread id `approve` returned had no chat row when read
  right after (`expect("thread")`), next to engine errors "journal append
  failed … No such file or directory". Not analysed.
- `bots::topics::a_blocked_goal_in_a_plan_session_needs_the_owner`
  (`topics.rs:1251`): the bot chat's last recorded prompt was the "[Plan …
  finished]" notice turn, not the owner's question: the test takes
  `seen_in(..).last()` and the notice turn can run after `say`. Probably a test
  ordering assumption (class 2); not verified.

`cargo fmt --all --check` and `cargo clippy -p cypher-engine -p cypher-harness
--all-targets -- -D warnings` are clean. Not done: 20 whole-binary runs with
`--test-threads=2`, and the other headless crates' suites (`cypher-sync`,
`cypher-rpc`, `cypher-doc`) were not run in this step (their code is untouched).

#### Remaining test sleeps

*Since step 4 the per-file counts in `scripts/ci/test-sleeps.txt` are
authoritative (CI rejects a sleep above them); the list below is the Rust
part as of 2026-12-07, with the reason for each. Line numbers have moved
since, and step 2c removed the nine sleeps it names; main added others
(pi-runtime's agy driver tests, the model service), counted in the file.*

Every `sleep(` call in Rust test code (files under `tests/`, `tests.rs`, and
`#[cfg(test)]` modules) at the end of step 2, 2026-12-07: **170** (step 1's
audit counted 179 matching lines including comments and the inline modules).
Reasons: *legitimate* ones may stay on the allowlist; *convert* and *not yet
converted* ones are the list that has to shrink. Generated by scanning the
tree; each reason was read off the code around the call.

**paused clock (virtual time; legitimate)** — 24

- `crates/engine/src/device_trust/tests.rs:170` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:512` — paused clock (callers are start_paused): lets spawned tasks run
- `crates/engine/src/device_trust/tests.rs:523` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:530` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:540` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:542` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:544` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:546` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:556` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:559` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:561` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:564` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:575` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:578` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:589` — paused clock (start_paused): advances virtual time
- `crates/engine/src/device_trust/tests.rs:597` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:528` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:548` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:561` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:627` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:637` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests.rs:1458` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests/sealed.rs:164` — paused clock (start_paused): advances virtual time
- `crates/sync/src/chat_client/tests/sealed.rs:209` — paused clock (start_paused): advances virtual time

**poll interval of a bounded wait loop (legitimate interval; local helpers fold into `support` in F2-7)** — 45

- `crates/engine/src/device_trust/tests.rs:71` — poll interval of a bounded wait loop
- `crates/engine/src/git/github/tests.rs:201` — poll interval of a bounded wait loop
- `crates/engine/src/host/doc_host.rs:1421` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/memory.rs:116` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/memory.rs:918` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/memory.rs:1027` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/memory.rs:1563` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/routines.rs:1170` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/topics.rs:1935` — poll interval of a bounded wait loop
- `crates/engine/tests/it/bots/work.rs:1941` — poll interval of a bounded wait loop
- `crates/engine/tests/it/e2e/encrypted_chats.rs:281` — poll interval of a bounded wait loop
- `crates/engine/tests/it/repos/diff_sync_churn.rs:36` — poll interval of a bounded wait loop
- `crates/engine/tests/it/repos/diff_sync_churn.rs:56` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sessions/session_migration.rs:284` — poll interval of a bounded wait loop
- `crates/engine/tests/it/support.rs:471` — poll interval of a bounded wait loop
- `crates/engine/tests/it/support.rs:487` — poll interval of a bounded wait loop
- `crates/engine/tests/it/support.rs:510` — poll interval of a bounded wait loop
- `crates/engine/tests/it/support.rs:556` — poll interval of a bounded wait loop
- `crates/engine/tests/it/support/e2e_edge.rs:506` — the mock Edge proxy polls its delay line (2 ms tick of a fake)
- `crates/engine/tests/it/sync/device_routing.rs:97` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/device_routing.rs:261` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/device_routing.rs:355` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/device_routing.rs:720` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/local_first.rs:416` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/local_first.rs:538` — poll interval of a bounded wait loop
- `crates/engine/tests/it/sync/local_first.rs:581` — poll interval of a bounded wait loop
- `crates/engine/tests/it/turns/crash_outbox_recovery.rs:193` — poll interval of a bounded wait loop
- `crates/engine/tests/it/turns/e2e.rs:1851` — poll interval of a bounded wait loop
- `crates/harness/src/claude/reap.rs:317` — poll interval waiting for a killed process group to go (bounded loop)
- `crates/harness/tests/claude.rs:574` — poll interval of a bounded wait loop
- `crates/rpc/tests/device_room.rs:346` — poll interval of a bounded wait loop
- `crates/rpc/tests/device_room.rs:705` — poll interval of a bounded wait loop
- `crates/rpc/tests/device_room.rs:1160` — poll interval of a bounded wait loop
- `crates/rpc/tests/device_room.rs:1366` — poll interval of a bounded wait loop
- `crates/sync/src/chat_client/tests.rs:179` — poll interval of a bounded wait loop
- `crates/sync/src/chat_client/tests.rs:1747` — poll interval of a bounded wait loop
- `crates/sync/src/chat_client/tests.rs:1793` — poll interval of a bounded wait loop
- `crates/sync/src/chat_client/tests/recovery.rs:335` — poll interval of a bounded wait loop
- `crates/sync/src/chat_client/tests/recovery.rs:346` — poll interval of a bounded wait loop
- `crates/sync/tests/common/mod.rs:60` — poll interval of a bounded wait loop
- `crates/ui/src/composer/send.rs:1982` — poll interval of a bounded wait loop
- `crates/ui/src/settings/setup.rs:460` — poll interval of a bounded wait loop
- `crates/ui/src/transcript/scroll/tests.rs:105` — frame pacing of a GPUI test loop (16 ms frame), bounded
- `crates/ui/src/transcript/scroll/tests.rs:440` — frame pacing of a GPUI test loop (16 ms frame) next to advance_clock
- `crates/update/src/tests.rs:611` — poll interval while a child process starts (bounded loop)

**simulated slow or late peer/agent inside a fake (legitimate)** — 9

- `crates/engine/src/host/doc_host/cache.rs:162` — a fake probe is slow while a lock is held (simulated slow call)
- `crates/engine/src/registry.rs:1178` — a fake harness answers `models()` late (simulated slow peer)
- `crates/engine/tests/it/sync/workspace_sync.rs:42` — scripted harness streams with a configured delay (simulated slow agent)
- `crates/engine/tests/it/turns/e2e.rs:104` — scripted harness streams with a configured delay (simulated slow agent)
- `crates/engine/tests/it/turns/e2e.rs:1303` — the harness asks its question a moment after starting (simulated agent timing)
- `crates/engine/tests/it/turns/e2e.rs:2064` — the harness finishes its turn later (simulated slow agent)
- `crates/engine/tests/it/turns/lost_runs.rs:104` — the harness child dies 2 s into the turn (simulated crash timing)
- `crates/ui/src/shell/tests.rs:985` — the fake engine releases its IPC listener late (simulated slow shutdown)
- `crates/ui/src/shell/tests.rs:1331` — the fake engine releases its lock late (simulated slow shutdown)

**moves the wall clock for timestamps (convert: injected clock)** — 3

- `crates/doc/src/registry/tests.rs:1133` — moves the wall clock so the next HLC stamp is later (convert: injected clock)
- `crates/doc/src/registry/tests.rs:2209` — moves the wall clock so the next HLC stamp is later (convert: injected clock)
- `crates/doc/src/registry/tests.rs:2213` — moves the wall clock so the next HLC stamp is later (convert: injected clock)

**live test against a real service, `#[ignore]`d (legitimate)** — 5

- `crates/engine/tests/it/e2e/live_edge.rs:305` — #[ignore]d live test against a real Edge: waits for remote persistence
- `crates/engine/tests/it/e2e/live_edge.rs:308` — #[ignore]d live test against a real Edge: waits for remote persistence
- `crates/engine/tests/it/e2e/live_edge.rs:396` — #[ignore]d live test against a real Edge: waits for remote persistence
- `crates/engine/tests/it/e2e/live_edge.rs:464` — #[ignore]d live test against a real Edge: waits for remote persistence
- `crates/rpc/tests/device_room.rs:811` — #[ignore]d live Edge relay test: poll interval while dialing

**real time past a product timer (convert: paused clock)** — 9

- `crates/engine/tests/it/bots/network.rs:1034` — counts pulls in a real-time window of the poll cadence (convert: paused clock)
- `crates/engine/tests/it/turns/turn_quiesce.rs:119` — real time past the quiesce watchdog window (product timer; convert: paused clock)
- `crates/engine/tests/it/turns/turn_quiesce.rs:316` — real time past the quiesce watchdog window (product timer; convert: paused clock)
- `crates/engine/tests/it/turns/turn_quiesce.rs:357` — real time past the quiesce watchdog window (product timer; convert: paused clock)
- `crates/engine/tests/it/turns/turn_quiesce.rs:402` — real time past the quiesce watchdog window (product timer; convert: paused clock)
- `crates/rpc/tests/device_room.rs:623` — real time past the dial cooldown (product timer; convert: paused clock)
- `crates/sync/tests/registry_transport.rs:346` — real time past the dial hedge (product timer; convert: paused clock)
- `crates/sync/tests/registry_transport.rs:391` — real time past the 1.5 s hedge (convert: paused clock)
- `crates/sync/tests/registry_transport.rs:416` — real time past the dial hedge (convert: paused clock)

**sleep-then-assert-absence (not yet converted)** — 55

- `crates/engine/tests/it/bots/agents.rs:617` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/file_roots.rs:605` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/network.rs:987` — settle, then counts pulls over a quiet window (not yet converted)
- `crates/engine/tests/it/bots/network.rs:989` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/network.rs:1008` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/network.rs:1020` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/network.rs:1032` — settle, then counts pulls over a quiet window (not yet converted)
- `crates/engine/tests/it/bots/routines.rs:1077` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/work.rs:770` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/work.rs:1179` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/work.rs:1486` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/work.rs:1565` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/bots/work/plan_level.rs:308` — asserts the level did not change yet (not yet converted)
- `crates/engine/tests/it/e2e/conversion.rs:457` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/e2e/encrypted_chats.rs:593` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/repos/turn_changes.rs:231` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/sessions/session_forks.rs:1490` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/subagents/child_bridge.rs:1338` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/subagents/subagent_status.rs:575` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/subagents/subagent_status.rs:722` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/sync/auth.rs:456` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/sync/local_first.rs:665` — asserts the Edge got no request after shutdown (not yet converted)
- `crates/engine/tests/it/sync/local_profiles.rs:512` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/sync/workspace_sync.rs:405` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/sync/workspace_sync.rs:576` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/claude_native.rs:253` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/claude_native_phase3.rs:964` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/context_recovery.rs:403` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/context_recovery.rs:458` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/goals.rs:305` — `settle()`: lets nothing happen for 600 ms before absence asserts (not yet converted)
- `crates/engine/tests/it/turns/goals.rs:1052` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/lost_runs.rs:735` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/queue_first_attachments.rs:120` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/queue_first_attachments.rs:429` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/queue_first_attachments.rs:486` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/restart_resume.rs:633` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/steer_ledger.rs:172` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/turn_quiesce.rs:245` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/turn_quiesce.rs:327` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/turn_quiesce.rs:425` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/turn_quiesce.rs:501` — sleep then assert nothing happened (not yet converted)
- `crates/engine/tests/it/turns/turn_quiesce.rs:654` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_client.rs:179` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_client.rs:306` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_client.rs:527` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_edge.rs:149` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_transport.rs:143` — sleep then assert nothing happened (not yet converted)
- `crates/sync/tests/registry_transport.rs:367` — real time past the dial hedge, then asserts no pull (convert: paused clock)
- `crates/sync/tests/registry_transport.rs:385` — asserts no pull before the 1.5 s hedge on real time (convert: paused clock)
- `crates/sync/tests/registry_transport.rs:397` — asserts no second pull after the hedge on real time (convert: paused clock)
- `crates/update/src/tests.rs:97` — asserts the cooldown holds (not yet converted)
- `crates/update/src/tests.rs:117` — asserts no release poll after an auth rotation (not yet converted)
- `crates/update/src/tests.rs:132` — asserts no further fetch (not yet converted)
- `crates/update/src/tests.rs:156` — asserts no further fetch (not yet converted)
- `crates/update/src/tests.rs:178` — asserts the fetch count (not yet converted)

**settle before the next step (not yet converted)** — 20

- `crates/engine/tests/it/bots/routines.rs:809` — 5 ms so the next run gets a later millisecond timestamp (convert: injected clock)
- `crates/engine/tests/it/bots/routines.rs:864` — 5 ms so the next run gets a later millisecond timestamp (convert: injected clock)
- `crates/engine/tests/it/bots/routines.rs:1012` — 5 ms so the next run gets a later millisecond timestamp (convert: injected clock)
- `crates/engine/tests/it/bots/work.rs:848` — lets the hand-over land before the next command (not yet converted)
- `crates/engine/tests/it/bots/work.rs:891` — a spawned task stops the work 300 ms into a long wait (simulated owner timing)
- `crates/engine/tests/it/e2e/conversion.rs:155` — lets the stopped engine release its store before the restart (convert: wait for shutdown)
- `crates/engine/tests/it/repos/diff_sync_churn.rs:103` — settle before the next step (not yet converted)
- `crates/engine/tests/it/repos/diff_sync_churn.rs:164` — settle before the next step (not yet converted)
- `crates/engine/tests/it/turns/chat_permission_level.rs:167` — settle before waiting for park (likely unnecessary; not yet converted)
- `crates/engine/tests/it/turns/follow_up_attachments.rs:134` — settle before waiting for park (likely unnecessary; not yet converted)
- `crates/engine/tests/it/turns/model_switch.rs:114` — settle before waiting for park (likely unnecessary; not yet converted)
- `crates/harness/tests/claude.rs:216` — lets the driver answer before the steer is dropped (not yet converted)
- `crates/harness/tests/claude.rs:823` — lets the recorded group start before the sweep (not yet converted)
- `crates/harness/tests/claude.rs:1079` — lets the level frame reach the driver (not yet converted)
- `crates/harness/tests/pi.rs:3121` — lets the probe start before invalidating (not yet converted: needs a probe-started signal)
- `crates/rpc/src/lib.rs:1334` — waits for the server to close the idle connection (convert: wait for the close)
- `crates/rpc/tests/device_room.rs:480` — lets the rotated token reach the link (convert: wait for the rotation)
- `crates/sync/src/chat_client/tests/recovery.rs:342` — settle before the next step (not yet converted)
- `crates/sync/tests/registry_transport.rs:128` — settle before the next step (not yet converted)
- `crates/ui/src/state/tests.rs:342` — lets the old engine go before the restart (not yet converted)


### Step 3 — iOS (apps/ios, including DiffRenderer)

- **F3-1 A comment's quote loses lines when rows are re-rendered under the
  selection (product + test).** Cause: `takeSelection()`
  (`apps/ios/DiffRenderer/src/renderer.mjs:468`) returns
  `getSelection().toString()`; the highlighter replaces plain rows after mount,
  which drops the replaced row from the selection. The test's
  `waitForHighlight` waits for `cachedFiles > 0`, a proxy that is true before
  the highlighted rows are in the DOM. Fix in the product: build the quote from
  the selection's row range (`data-line` of anchor and focus rows + the source
  text) so a re-render cannot change it, or preserve the selection across row
  replacement; expose a real "highlighted rows mounted" signal in
  `cypherDiff.inspect()` for tests. Regression: in the test, select, then force a
  re-render (a test hook that re-applies highlighting), then comment; assert all
  three lines. Prove: before, the forced re-render fails 100 % with the CI value.

  *Fix & evidence (step 3).* Pierre rebuilds a view's rows with `innerHTML`
  on every forced render (`File.applyFullRender`, `FileDiff.applyHunksToDOM`),
  and a highlight result arriving is one (`handleHighlightRender` →
  `rerender`); a virtualized view applies it a frame or more after the
  worker's cache holds it, which is the window the old `cachedFiles` wait left
  open. Product: `renderer.mjs` wraps the base `render` of both view classes and
  carries a selection whose ends sit in rows across the rebuild, by
  `data-line-index` and character offset (`holdSelection`), so neither the
  visible selection nor the Comment's quote changes. `inspect()` now reports
  `highlightsPending` (worker tasks + results that arrived but are not applied
  yet) and `highlighted`; `waitForHighlight` waits on that.
  `cypherDiff.rebuild()` forces the rebuild at a chosen moment. Regression:
  `testCommentTakesTheSelectedCodeWithoutLineNumbers` selects lines 3–5, calls
  `rebuild()`, checks the selected row node is gone from the DOM, then
  comments; `testASelectionSurvivesItsRowsBeingRebuilt` checks the visible
  selection. Before (fix switched off, hook kept): both fail on the first run,
  the quote being exactly CI's value `let value3 = 3\nlet value4 = 4\n`
  (`target/ios-no-flakes/before-f31.log`). After: pass. The test's
  "nothing selected" check no longer sleeps 300 ms: it comments on line 1
  afterwards and waits for that quote, the page answering in order.
- **F3-2 NavigationChrome pop never settles.** *Superseded (step 2c): the
  root cause was found on `cypher/agy-round-8-ios-nav` and is on main
  (`UINavigationController.isBetweenScreens`, report
  `docs/development/agy-round-8-ios-nav.md`): "no transition coordinator" is
  also true for a push UIKit has taken but not started, and a path write in
  that gap is dropped. The frame-boundary theory below was not it; the merge
  kept main's `NavigationChromeTests.swift` (step 3's `settleTransition` is
  gone). `nextFrames()` stays in `TestSupport.swift` for the composer and
  notification tests that use it as a frame boundary.* First prove the mechanism: make
  `waitUntil` failures report state (here `nav.viewControllers.count`,
  `transitionCoordinator`, `driver.path`); reproduce by issuing `removeLast` at
  the earliest moment after the push (the CI timing). Then fix in the test: wait
  for SwiftUI's own acknowledgement (the destination's `onAppear`/path observed
  by the destination) before popping, or drive without animation where the test
  only checks the bar items. If the lost pop reproduces with a real user flow
  (back tap during a push), it is a product bug: fix there.

  *Fix & evidence (step 3): mechanism suspected, not reproduced locally.* The
  CI job logs of all four failures (`target/flakes/logs/136721460887.log`,
  `137227750017.log`, `139028014224.log`, `145838844515.log`) show SwiftUI's own
  warnings in this test seconds before the
  30 s timeout: `Update NavigationRequestObserver tried to update multiple
  times per frame` and `Update NavigationAuthority bound path tried to update
  multiple times per frame`. SwiftUI applies one write of a bound path per
  frame; the test wrote `removeLast()` the moment UIKit reported the push done,
  the frame in which SwiftUI writes the path back for the finished push, and a
  dropped write leaves the stack and the path apart for good. Four injected
  interleavings, 5 runs each, all passed locally (no warning, no lost pop): the
  pop inside the push's `transitionCoordinator` completion, the pop from a
  `CADisplayLink` tick at the first frame UIKit reports done, the pop
  mid-push, and the pop one frame later. So the fix rests on the CI warning,
  not on a local reproduction. Test fix: `settleTransition` waits for UIKit
  and then `nextFrames()` (a `CADisplayLink`-counted frame boundary in
  `TestSupport.swift`, an event, not a time) before the next path write; the
  failure message now carries `viewControllers.count`, whether a transition
  is running and `driver.path`, so a recurrence says which state it stuck in.
  The same frame boundary replaced the 300 ms "home mounted" sleeps in
  `NotificationNavigationTests` (a tap writes the path right after the stack's
  first one). Product: the app writes the path programmatically on a
  notification tap (`SessionNavigation.openingNotification`); a tap landing
  in the frame a push completes would hit the same drop. Not reproduced, not
  changed; noted for whoever sees a notification open nothing.
- **F3-3 Reading position moves after it was held.**
  `testSourceVirtualizationPreservesReadingPosition…`
  (`apps/ios/CypherTests/Workspace/WorkspaceDiffWebTests.swift:600-626`): the
  anchor is restored, then later reflow frames move it (166 → 197). Fix in the
  renderer: re-anchor until layout is stable (ResizeObserver settles) and report
  "reflow done"; the test waits for that signal and asserts once.

  *Fix & evidence (step 3).* Product: `updateSource` (`renderer.mjs`) pinned
  the line once, two frames after `setOptions`, while Pierre went on measuring
  wrapped rows over later frames, each measurement moving every row below it
  (a visible jump for a reader toggling wrap). It now re-pins the line every
  frame until the document height and the line's position hold for three
  frames in a row (or the reader scrolls), and only then posts `rendered`.
  Test: no `eventually`; one assertion after `rendered`. Before (the old
  renderer swapped into the built app, same test): 3 of 20 runs failed with
  CI's shape, line 197 drifting to 172/174 (`target/ios-no-flakes/before-f33.log`).
  After: see the 20× counts below. A frame count, not a time, bounds the loop.
- **F3-4 Cut-off checkpoint test on wall time.**
  `ChatRoomCatchUpTests.testACutOffCheckpointDownloadResumesWhereItStopped`
  (`apps/ios/CypherTests/Sync/ChatRoomCatchUpTests.swift:308-322`): a fixed 100 ms
  `Task.sleep` before `drop()` and a 10 s wall-clock `eventually` for the first
  load to give up. Drive the give-up from the test clock (the stub's attempts and
  the backoff on `clock`), wait on the stub's own "attempt N started" signal.

  *Fix & evidence (step 3).* Where the brief was wrong: the give-up does not
  run on any clock: `fetchCheckpoint` retries immediately (four attempts, no
  backoff), the stub's `.fail` replies end each at once. The CI log
  (139706656246) shows the four attempts done by 05:19:00.934 and the
  client's next line ("checkpoint fetch failed") at 05:19:11.903, with nothing
  left to wait on in between: the whole process stalled ~11 s (the client's
  actor and the test's poll were both silent). The test's private
  `eventually` (`TestSupport+RoomSockets.swift`) ran on `Date()` with a 10 s
  budget and, waking past its deadline, failed without checking the condition
  again. Fix: `eventually` is now a thin wrapper over `waitUntil` (one budget,
  `ContinuousClock`, a last check after the deadline, the message an
  autoclosure so it can carry state) for every room test; the 100 ms sleep
  before `drop()` went (URLSession hands a task's data to its delegate before
  its completion, so the drop cannot overtake the 4000 bytes). Not reproduced
  by injection (stalling the whole process deterministically was not
  attempted); the evidence is the log's 11 s gap. 20× counts below.
- **F3-5 Product deadlines in tests.** The renderer's 8 s highlight deadline and
  8 s worker-init timeout (`renderer.mjs:307,450`), `WorkspaceDiffWebView.renderDeadline`,
  `MermaidRenderer.renderDeadline`: make them injectable from tests (as
  `renderDeadline` already is for the native side) so tests that check the
  timeout path use a short deadline and every other test disables it.

  *Fix & evidence (step 3).* `WorkspaceDiffWebView.highlightDeadline` (8 s)
  now travels in the render payload; the page uses it for the worker's
  initialisation timeout and the busy-highlight deadline.
  `WorkspaceDiffWebTests.setUp` raises it with `renderDeadline` to the 60 s
  launch budget, so no diff test meets a product timer it does not test.
  `MermaidRenderer.renderDeadline` was already a static the tests can set.
  No test exercises the highlight-timeout path today (none did before).
- **F3-6 Fixed sleeps in CypherTests.** 30 lines: `NotificationNavigationTests.swift`
  (1200/800/600/400 ms layout waits), `WorkspaceDiffWebTests.swift` (`Fixture.wait`
  100 ms poll + its own `eventually`), `ComposerDraftTests.swift`,
  `TestSupport+RoomSockets.swift`. Replace with `waitUntil` on the real condition;
  fold the private `eventually` helpers into `TestSupport.swift`'s `waitUntil`
  (one budget, `@MainActor` condition, failure message carries the last state).

  *Fix & evidence (step 3).* 30 → 6 sleep lines in `apps/ios/CypherTests`.
  New in `TestSupport.swift`: `waitUntil(_:in:script:)` (a page condition; a
  script may return a string describing what it saw, and the failure reports
  the last one) and `nextFrames()`. Gone: `WorkspaceDiffWebTests`'s private
  20 ms `eventually` and 100 ms `Fixture.settle` loop, the source-fallback
  poll loop, the 1.5 s timed context load (now a gate the test opens), and
  the sleeps before absence checks (a JS round trip for the bridge, the rows of
  the second gap, the reopened file's folded context);
  `NotificationNavigationTests` 1200/800/600/400/300/900 ms (focus, a frame
  boundary, then a wait for the laid-out state the assertions describe;
  `pendingBoard == nil` plus a frame for the gone item); `BotDemoTests` 2 s
  (waits for the pass to end); `SessionWindowTests` 100 ms (the second
  `loadEarlier` is refused synchronously, so nothing can land later);
  `ComposerTextInputTests`/`ComposerDraftTests` 100/100/50 ms (a frame
  boundary); `ContextRecoveryTests`' 50 ms stage sampler (could miss a stage
  shorter than its period) → an Observation-driven recorder; the room tests'
  `eventually` (F3-4). **Sleeps that stay (allowlist for step 4):**
  - `CypherTests/TestSupport.swift:48`: `waitUntil`'s own 10 ms poll interval.
  - `CypherTests/TestSupport+RoomSockets.swift:159`: `settle()`, 10 × 1 ms to
    let the client's actor run after the test moves the manual clock; used by
    many room tests as "after the advance, before asserting". Not converted in
    this step (each call site needs its own barrier); a candidate for step 4's
    count-only-goes-down list.
  - `CypherTests/Workspace/WorkspaceDiffWebTests.swift:175`: 250 ms after a
    blocked navigation, then asserting the URL did not change. The policy
    decision cancels without any callback the test can await; a hook would be
    needed in `decidePolicyFor`.
  - `CypherTests/Workspace/WorkspaceDiffWebTests.swift:227`: 20 ms between
    eight input updates: pacing so each reaches the view (the test is "the
    latest input wins while the page starts"), not a wait for a condition.
  - `CypherTests/Workspace/WorkspaceDiffWebTests.swift:168`: a JS
    `setTimeout(…, 2000)` that resolves "timeout" if no CSP violation fires: a
    bound on a failure, the pass path resolves on the event.
  `CypherUITests` (19 sleeps, not in CI) were not touched.
- **F3-7 Animation in unit tests.** 21 lines; where a test checks structure, not
  motion, disable animations for the hosted window (`UIView.setAnimationsEnabled(false)`
  / a `Transaction` with `disablesAnimations`) instead of polling for transitions.

  *Fix & evidence (step 3): reviewed, kept.* The 21 lines are deliberate:
  `RunProgressTests` drive the tween with an explicit `now:` (a test clock,
  no real animation); `NavigationChromeTests` is about bar items *across*
  animated push and pop (the bug it guards showed only when animated); in
  `NotificationNavigationTests` the animated pop is the case under test (a
  tap arriving mid-pop). Turning animation off would delete what they test.
  What made them flaky was how they waited, fixed in F3-2/F3-6: waits are on
  UIKit's own state (`transitionCoordinator == nil`, controller count) plus a
  frame boundary before the next path write, never a time.

*Step 3 proof runs* (local, iPhone 17 / iOS 27.2 simulator, Xcode 27.2,
`-test-iterations` on the command line only, never in CI config):
`WorkspaceDiffWebTests` (18 tests) × 20, `NavigationChromeTests` (2) × 20,
`ChatRoomCatchUpTests` (7) × 20: **540 of 540 passed**
(`target/ios-no-flakes/iter20.log`). F3-6's classes × 20 —
`NotificationNavigationTests` (4), `ContextRecoveryTests` (9), `BotDemoTests`
(10), `SessionWindowTests` (6), `ComposerTextInputTests` (6),
`ComposerDraftTests` (4): **780 of 780 passed** (`iter20b.log`). Full
`CypherTests` once: **887 tests, 0 failures** (`full.log`).

## Step 2c, 4 and 5 (2026-12-14, `cypher/no-flakes-2`)

Branch `cypher/no-flakes-2`, continuing `cypher/no-flakes` (`844c7692`), commit
only. Machine: the shared Mac mini (8 cores, 8 GB) with up to five other
sessions building; load average 10–110 during the runs below, which is the
point of a stress run here.

### The merge of main

`origin/main` `1d53fa62` merged in (`32563aff`). Resolutions:

- `NavigationChromeTests.swift`: main's file, whole (its F3-2 fix,
  `isBetweenScreens` in `HomeRows.swift`, used by `NavigationProbe` and the
  nav tests), over step 3's frame-boundary attempt.
- `turns/e2e.rs`: main's two waits for the settled Idle status (`0a33c10f`).
- `session/titles.rs`: main had added its own one-title-per-chat guard
  (`InFlightTitle`, agy round 8); it stays, and F2-1's parts go on top of it:
  the conditional write (`rename_chat_if_untitled`), the `settled_calls()`
  barrier the titling e2e test waits on, and the `before_title_write` seam
  with its regression `a_rename_between_the_check_and_the_write_wins`.
  Step 2's `one_generation_per_chat_at_a_time` was dropped as a duplicate of
  main's `a_chat_being_titled_is_not_titled_twice_at_once`.
- `run_task.rs`: F2-6's ownership-checked final status and finish points,
  around main's new hand-back of steers a refused run took in
  (`hand_back_orphans`).

After the merge: engine `it` 455/0, engine `session::` lib tests 100/0.

### CI failures since step 3 (2026-12-09 → 12-14)

Every failed or cancelled job of every attempt of the 60 latest `ci.yml` runs
(`actions/runs/<id>/attempts/<n>/jobs`), logs read for each test failure:

| when (UTC) | run / job | test | class | status |
|---|---|---|---|---|
| 12-11 19:59, 12-14 16:04 (main) | 48864053124, 49329938072 | `turns::e2e::wrong_id_respond_is_rejected_and_correct_answer_still_resumes` (`e2e.rs:1264`) | proxy wait: status read right after the entry completes | fixed on main by `0a33c10f` (kept in the merge) |
| 12-13 08:03, three PR branches at once | 49085008591, 49085008280, 49085007154 | `subagents::child_bridge::a_question_forwarded_into_an_ended_parent_stays_asking` | **real break, not a flake**: the expectation predated permission card 3b ("Requested by: planner · …") | fixed by `ab72bfcc` (test expectation); the re-pushes passed |
| 12-13 08:38 (main) | 49088140240 | iOS `ChatRoomClientLifecycleTests.testDeadlineTeardownRedialsOnce` ("liveness tick never re-armed", 30.4 s) | main's old `eventually` (10 s on `Date()`, gives up on waking without a last check): F3-4's mechanism | fixed on this branch since step 3 (`93bd7586`, `eventually` = `waitUntil`); main does not have it yet. Probable, not proven: the log cannot say whether the process stalled |
| 12-13 20:09 (PR #115, 2 attempts) | 49157733186 | iOS `NavigationChromeTests…AnimatedPushAndPop` | F3-2 | fixed on main (`isBetweenScreens`) |
| 12-13 22:49 (main) | 49174794159 | `bots::network::an_engine_start_pulls_every_room` (`network.rs:1052`, `left: 1, right: 0`) | proxy wait: the pull stores the question, then acknowledges the ask | already fixed on this branch by F2-3 (`66be0926`, `wait_eq` on the ack); main lacks it |
| 12-13 22:49 (main) | 49174794159 | iOS `WorkspaceDiffWebTests.testPresentationGeometryAndContextStates` (`:479`, 68.0 vs 68.00000190734863) | exact float equality on a mid-transition read | fixed, below |
| 12-14 09:10 (main) | 49251301486 | iOS `WorkspaceDiffWebTests.testCommentTakesTheSelectedCodeWithoutLineNumbers` (`let value3…\nlet value4 = 4\n`) | F3-1 | fixed on this branch since step 3 (`483a9887`); main lacks it |
| 12-14 16:25 (main, attempts 1–3), PR runs | 49334588072 and others | Test (macOS) / Lint (macOS) cancelled with no step | no runner (c) | infrastructure |

The Keychain `-25299` failure the brief places "in recent ci.yml runs" is in
none of them (every failed job's log searched, and the passing iOS/macOS jobs
of 12-14 too). It was a local full `CypherTests` run in another session
(2026-12-14 ~00:00 UTC, "a Keychain fixture (-25299)"). Fixed below.

### Each flake: cause, fix, proof

| flake | cause | fix | proof | commit |
|---|---|---|---|---|
| Keychain `-25299` (`NotificationTests`' fixture `Keychain.save`, local) | **product**: `Keychain.save` deleted then added; two saves of one key at once (the host app's token refresh and the test's fixture; in the app a refresh and a sign-in) both deleted and the second add failed with `errSecDuplicateItem`, its value lost | `Keychain.save` is an upsert: update, add when missing, an add that meets an item added meanwhile becomes an update | new `KeychainTests.testConcurrentSavesOfOneKeyAllSucceed` (8 writers × 50 rounds): old save 3/3 iterations fail, ~265 of 400 saves `-25299`; new 10/10 (90 test runs with `NotificationTests`, `AuthTests`) | `f6cdaa48` |
| `testPresentationGeometryAndContextStates` (CI 12-13) | test: bit-exact equality of a rotated chevron's center; it turns with a 140 ms CSS transition and a mid-turn read goes through the rotation's trigonometry | compare each value within 0.01 px (under WebKit's 1/64 px layout unit) and print both arrays. Product left alone: 1.9e-6 px is rounding, not a moved pixel, so pixel-aligning the geometry would fix nothing a user sees | 10/10 locally (the failure needs a mid-transition read; not injected) | `f18811f0` |
| `turns::command_signatures` (3 tests; stress) | test proxy: a command resolves `Applied` at dispatch; the harness records the request when the run starts | wait for the recorded request | injected 200 ms run start: old 3/3 fail with the stress values (`left: None`, `["signed and retried"]`), new 3× pass. Stress before: 4 of 75 runs failed | `bf1f64ad` |
| `bots::work::an_approved_plan_runs_in_its_own_thread_from_a_brief` (stress, `work.rs:400`) | test proxy: the host marks work Running with its thread id before it writes the thread's chat row (crash repair by design; one host loop, so no double create) | the rig's `approve` waits for the chat row | injected 300 ms between the two writes: old fails at `work.rs:400` ("thread"), new 3× pass | `bf1f64ad` |
| `turns::goals::a_goal_survives_an_engine_restart` (load) | test asserted a transient: the second engine's boot recovery may already have run the continuation | "not a stop" = active with the continuation pending, or complete | a 3 s pause before the read: old fails (`left: "complete"`, `right: "active"`), new passes 3× | `bf1f64ad` |
| `bots::topics::a_blocked_goal_in_a_plan_session_needs_the_owner` (stress) | test took `seen_in(..).last()`; the host's plan notice is a turn of its own in the bot chat and can come after the owner's | read the owner's turn | not injected; 75 stress runs green | `bf1f64ad` |
| `bots::topics::hard_size_rolls_at_turn_end` (stress) | the topics host rolling between the test's steps | already fixed on main by PR #115 (`hold_topics_host`) | — | (main) |
| `git::github::tests::previews` (4 tests at once; found by this step's whole-lib stress) | wall-clock budget: success tests ran under the product's 5 s hover deadline and a stalled machine crossed it (`Unavailable { Unreachable }`); the deadline test asserted < 3 s of wall clock for a 200 ms deadline | the scripted GitHub has no deadline; the deadline test runs on a paused clock and checks the call ends at 200 ms of runtime time. Same for the `it` test `resolve_git_ref_answers_for_the_chats_checkout` (2 s) | whole engine lib, 2 copies × 8 runs: before 5 of 16 runs failed (this and the next), after 0 of 16 at load 80–109 | `1db35b7f` |
| `session::model_service::…an_idle_process_stops_and_the_next_request_starts_it_again` (whole-lib stress, `unwrap()` on None at `:535`) | test read the pid right after a request, racing the 300 ms idle stop it later waits for | the pid comes from the fake's start log; "kept up while in flight" is the 900 ms request answered by the one process | same 16-run stress as above | `1db35b7f` |
| `delete_routine` gaps (F2-6, open since PR #67) | **product**: a later write recreated what the owner deleted — see below | see below | injected (below) | `23ab7ac8` |
| `bots::topics::the_close_pass_summarizes_and_catches_missed_decisions` (step 1's Linux rounds 8×; here 1 of 30) | test proxy: `finish_topic` writes the topic row (`Done`), then names its chat; `close_a_topic` waited for the row, the test read the chat (`left: "Release desk"`) | the helper also waits for the chat's title | `bots::topics` 3×15 after: 0 | `d35a1246` |
| `sync::local_first::headless_sign_out_closes_joined_edge_rooms_and_stops_daemon` (whole `it` binary, 2 copies: 2 of 6 runs) | test's own 5 s budget: "headless IPC did not start" while the loaded engine took 4.1 s to listen (its log) | `support::connect_ipc` / `support::within` on the shared budget; every hand-rolled `timeout(N s, …)` (21) and deadline loop (25) in the `it` tests folded into it (F2-7) | whole `it` 457/0; whole-binary stress below | `65efdc3b`, `59823a2a` |
| `bots::topics::idle_gap_starts_a_new_topic` (step 6 ×1; here 2 of 45) | test waited for a transient state: this rig's close pass ends without `finish_topic`, so the row is `Running` only until the host settles the failed pass, then `Pending` again (retry in 15 min); "not `Pending`" needed the test to catch that window | wait for the pass the row records when it starts (kept on failure) | a 3 s stall injected into the test after the roll: old wait fails as seen ("timed out after 30 s waiting for the close pass", the row `Pending` with its pass recorded), new 3/3 pass; `bots::topics` 3×5 0, whole `it` 457/0 | `4460fa6e` |
| `bots::topics::owner_topic_command` (step 1's Linux rounds ×5, name only; not reproduced by stress here) | **product**: `topic_command` registered the owner's request and woke the topics host before the command path wrote the `/topic` message and its reply into the chat; a host that got there first closed and sealed the old topic without its own last two entries | `TopicsHook::topic_command` only decides; `topic_requested` registers the request after the message and reply are written | a pause injected between the decision and the writes: old order with 1.5 s (past the host's 500 ms debounce) 3/3 fail at `topics.rs:741`, the old topic holding only `["hello", "ok"]`; new order, same pause, 3/3 pass. Whole `it` 457/0, lib 577/0 | `6f618861` |
| `bots::memory::sessions_share_their_projects_memory_and_start_with_it` (here: 1 of 12 loaded whole-binary runs, "No past conversations match "invoice_rounding"") | **product**: the search index's pass ran between the chat's creation and its first stored snapshot and recorded "no copy"; `find` never read such a chat, and only a chat row change or the 2-minute rescan wakes the next pass, so a new chat was unsearchable for up to two minutes | `find` reads "no copy" chats after the unindexed ones while the scan budget lasts | new case in `bots::tests::search_falls_back_to_scanning_unindexed_chats`: old `find` fails (`["indexed", "titled"]`), new passes; lib 577/0, `it` 457/0, `bots::memory` 3×5 0 | `a6a52552` |
| `cypher-harness` `shell_env::unix::tests::falls_back_when_interactive_attempt_hangs` (here: 3 of 18 crate-wide parallel rounds, `unwrap()` on `None`) | wall-clock budget: one 400 ms budget per attempt meant to cut the hung interactive attempt short also bounded the healthy `-lc` fallback, which a loaded machine (spawning `sh` and `env`) took longer than; the product gives each attempt 5 s | the test uses the product's `ATTEMPT_TIMEOUT` and asserts what it means (the 60 s hang was not waited out); it takes ~5 s | harness lib 3×6 after, 0 (a lighter load than the rounds that showed it) | `c10de0f0` |
| `subagents::child_bridge::a_parent_between_turns_still_gets_the_question` (here: 1 in 6 whole-binary runs beside the other crates; `index out of bounds` at `child_bridge.rs:1306`) | **torn local read**: `push_message` writes an entry as several Loro operations (entry map, fields, parts list, each part's nested lists) and commits at the end; Loro applies each at once, so a reader on another thread saw the forwarded Input part before its question list was filled | the test helper takes an open question once its questions are there (5 call sites). Product side open (below) | `child_bridge` 2×10 beside the whole binary 2×2 after, 0 | `76d7a4fc` |
| torn local reads of a chat doc (product; behind the `child_bridge` row above) | `push_message` wrote an entry as several Loro operations and committed after the last; a reader on another thread saw it half-built | `SessionDoc` holds one `RwLock`: `push_message` and `queue_signed_command` hold it for their operations (commit after), `read_entries`, `read_commands`, `read_commands_with_auth` while they read | new `cypher-doc` tests with a polling reader thread: `a_pushed_question_is_never_read_without_its_questions` old 20/20 fail (e.g. 4 half-written entries in 7 reads), new 20/20 pass; `a_signed_command_is_never_read_without_its_signature` 20/20 pass either way (that attach is already one operation); doc 163/0, sync green, engine lib 577/0, `it` 457/0 | `d3c628e5` |
| `bots::network::revoking_disconnects_both_sides` (here: 1 in a heavy mixed run, `network.rs:697` count 0 vs 1) | test proxy (F2-3's class): each host writes the connection row, then logs its activity | wait for each count; also the `ConnectionAdded` counts of `an_invite_connects_both_bots…` | `bots::network` 3×5: revoking 15/15 | `43fd11fe` |
| pi-runtime `agy-driver/driver.test.mjs` "N2: an owner who does not answer within the plugin's hook timeout" (step 4, load ~120) | test raced two clocks: with a 2 s plugin timeout the driver withdraws at 1.8 s and denies at 1.9 s from the hook's connection, the fake agy killed the hook at 2 s from its spawn; a slow hook start ate the margin (production margins: 5 s and 10 s) | the fake agy no longer kills in this test (what it checks is Cypher's own withdraw and deny; the margins' order is `hookBudget`'s arithmetic, tested beside it) | 400 ms busy start injected into the hook process: with the kill 3/3 fail (`Cannot read properties of null (reading 'decision')`), without 3/3 pass; final 10/10, file 89/89 | `ee891407` |

#### The delete_routine gaps (product)

- *A run queued but not yet started*: deleting a routine interrupts its
  session (no run yet: a no-op) and deletes the row; the pending Run then
  executed and `execute_run`'s claim-on-first-command recreated the deleted
  row, so the session came back and ran. The same happens to any Run synced
  from another device after a delete.
- *A delete issued on a non-host device*: that device's interrupt finds no
  run (it runs on the host), and the host's run's next write (its answer's
  preview, an activity bump) claimed the missing row back.
- A third path found while fixing: the routine host writes its fields with
  `put_record` ("creating it if missing"), so a host mid-start after a
  delete recreated a half routine (host fields only) and queued its run.

Fix: `WorkspaceHost::claim_chat` never claims a tombstoned chat (checked again
under the write's lock) and reports whether the row exists; `note_message` and
`touch_chat_activity` skip a deleted chat; a Run for one is rejected ("the chat
was deleted before this run started"); the routine host writes onto an
existing routine only (`put_existing_record`) and queues nothing for one
deleted while it was set up. Regressions
`bots::routines::a_run_for_a_deleted_routine_session_never_starts` and
`…::a_routine_deleted_on_another_device_mid_run_stays_deleted`: with the
tombstone check switched off both fail 3/3 (`Applied` instead of `Rejected`;
the session row back after the answer), with it 3/3 pass. Whole `it` 457/0,
engine lib 577/0. The `put_existing_record` path has no injected test (it
needs a pause inside the routine host's pass).

### Stress runs (this step)

| what | runs | failures |
|---|---|---|
| the stress-found tests (`command_signatures`, `local_profiles`, the two topics and work tests, goals restart), 3 parallel copies, plus every test whose name matched a stray filter (~50 more per run) | 75 | 4, all `command_signatures` (fixed above) |
| engine lib `auth::`, 3 copies | 90 | 0 |
| whole engine lib, 2 copies | 16 | 5 (previews ×2 runs, model service ×3), fixed above |
| whole engine lib after `1db35b7f`, 2 copies | 16 | 0 |
| areas touched by the F2-4 conversions, 2 copies | 10 | 0 |
| whole `it` / whole engine lib after `23ab7ac8` | 1 / 1 | 0 / 0 |
| whole `it` binary, 2 copies (before `65efdc3b`) | 6 | 1: `turns::custom_commands::a_custom_command_syncs_lists_and_runs_on_pi_and_claude` (open, below) |
| whole `it` binary, 2 copies, debug engine logs | 6 | 2: `headless_sign_out…` (fixed, `65efdc3b`) |
| `custom_commands` test alone, 3 copies | 90 | 0 |
| step 1's modules (`bots::topics`, `subagents::child_bridge`, `bots::network`, `turns::lost_runs`, `e2e::conversion`, `bots::work`), 3 copies | 30 | 1: `the_close_pass…` (fixed, `d35a1246`) |
| `bots::topics` + `demos::turn_changes`, 3 copies | 45 | 2: `idle_gap_starts_a_new_topic` (open, below) |
| `bots::topics`, 3 copies, debug engine logs | 60 | 0 |
| whole `it` binary, 3 copies (`d35a1246`) | 6 | 0 |
| step 1's not-yet-reproduced modules (`turns::lost_runs`, `subagents::child_bridge`, `bots::network`, `bots::work`, `e2e::conversion`), 3 copies | 36 | 0 |
| files of the second F2-4 batch, 3 copies | 15 | 0 |
| whole `it` binary, 3 copies (`4460fa6e`) | 12 | 1: `bots::memory::sessions_share_their_projects_memory…` (fixed, `a6a52552`) |
| whole `it` binary, 3 copies (`a6a52552`) | 12 | 0 |
| whole `it` binary 2 × 3 beside one copy of the other crates' binaries × 3 | 6 + 3 | 1: `child_bridge::a_parent_between_turns…` (`76d7a4fc`, product side open) |
| `child_bridge` 2 × 10 beside the whole binary 2 × 2 (`76d7a4fc`) | 24 | 0 |
| whole `it` 3 × 3 beside one copy of the other crates × 3 (`e5d27255`) | 9 + 3 | 3: `runs_launch_from_signed_records_not_the_row` (unexplained, below), `revoking_disconnects_both_sides` (fixed, `43fd11fe`), `cypher-sync` backoff dial count (open, below) |
| `bots::network`, 3 copies (`43fd11fe`) | 15 | 1: `the_owners_photo_reaches…` (open) |
| every other headless crate's test binaries (48: doc, sync, rpc, update, harness, net, e2e, …), 2 copies × 3 rounds, then 3 × 4 | 6 + 12 | 3, all `shell_env::…falls_back_when_interactive_attempt_hangs` (fixed, `c10de0f0`) |

### F2-4 and F2-7: sleeps and local waits

F2-4, fifteen sleeps converted, each to a barrier or to the condition it
stood in for:

- `9fb3a043` (9): the work host's "a pass left it alone" (`bots::work` ×4,
  `work::plan_level` ×1) waits for a pass that began after the change
  (`Bots::work_passes()`, begun/finished counters around each pass: read
  `begun` after the change, wait until `finished` passes it);
  `bots::routines` runs the routine host's pass (`schedule_now`) before "held
  for the turn"; `bots::agents` waits for the final status (written after the
  last entry); `turns::lost_runs` and `turns::claude_native` drop sleeps whose
  absence was already decided (the only command that could start a turn had
  resolved `Rejected`; the refusal happens while resolving the harness).
- `d36e2595` (6): "the drain left this command alone"
  (`turns::queue_first_attachments` ×3, `sync::workspace_sync` ×1) runs one
  drain pass after the queue (`DocHost::drain_now`, a test seam) and asserts
  after it; `subagents::subagent_status` waits for the owner's run to be gone
  (its end terminalizes Running subagents before it removes the run);
  `e2e::encrypted_chats` waits for the envelope the unlock writes.

F2-7, first two parts (`65efdc3b`, `59823a2a`): `support::within` (any awaited
event, on the shared `WAIT_BUDGET`, naming what it waited for) and
`support::connect_ipc`; all 21 hand-rolled `tokio::time::timeout(N s, …)`
waits and all 25 local deadline loops (5–30 s) in the `it` tests now use the
shared budget. Kept: two absence windows (600 ms, 100 ms) and one 2 s
best-effort wait. Third part (`57dd0b29`): `support::wait_blocking` polled
with `std::thread::sleep` (its own 10 s budget) inside multi-thread tokio
tests, holding one of the runtime's workers (CI runners have 2–4) while
the work it waited for ran on the same runtime; its 37 call sites
(`subagents::child_bridge`, `sessions::session_forks`,
`sessions::side_chats`) await `support::wait_for` and it is gone. That this
explains step 1's four `child_bridge` names is a suspicion, not shown. **Not done:** ~40 sleep-then-assert sites listed under
[Remaining test sleeps](#remaining-test-sleeps) (each needs its own barrier:
the goal host's `settle()`, the quiesce windows, the pull cadence in
`bots::network`, the sync/registry transport tests, `update` polls, the
re-dispatch checks whose dispatch is spawned), the local poll helpers outside
`it` (`sync`, `rpc`, `harness`, `update` crates), and the custom `impl
Harness` fixtures' interrupt behaviour. The guard holds them where they are:
CI refuses any new sleep.

### Guard (step 4)

`scripts/ci/check-test-sleeps.py` (`d36780cb`, with unit tests) counts the
sleeps in test code: Rust files under `tests/`, `tests.rs` and `#[cfg(test)]`
modules; `Task.sleep`/`Thread.sleep`/`usleep`/`asyncAfter` in the iOS test
targets; `setTimeout`/`setInterval`/`sleep(` in pi-runtime and Edge test files
and their support. Each file is checked against `scripts/ci/test-sleeps.txt`:
at most its count, an unlisted file none, and a count that drops must be
lowered in the same change, so the list only shrinks. It runs in
`scripts/check.sh scripts`, which CI's "Scripts and workflows" job runs (green
on every soak run). Start: 241 sleeps in 97 files after the merge; now 223 in
93. Not done from the step-4 list below: the lint for local wait helpers, the
nightly dispatched run with a flake report, the PR-template rule, and
`CypherUITests` in CI.

### Soak (step 5)

Dispatched `ci.yml` runs (`workflow_dispatch` runs every job, iOS included) on
throwaway branches `cypher/no-flakes-soak-01…08`, one run per branch (the
workflow's concurrency group is per ref). These are on **earlier heads** of
this branch, not the final one; attempt n is a `gh run rerun --failed` of
jobs that never got a runner.

| branch | head | run | attempts | test failures | other |
|---|---|---|---|---|---|
| soak-01 | `d36780cb` | [49375006422](https://github.com/GeoffreyChen777/cypher/actions/runs/49375006422) | 2 | 0 | a1 Lint (macOS) no runner |
| soak-02 | `d36780cb` | [49375012488](https://github.com/GeoffreyChen777/cypher/actions/runs/49375012488) | 2 | 0 | a1 Test + Lint (macOS) no runner |
| soak-03 | `d36780cb` | [49375018711](https://github.com/GeoffreyChen777/cypher/actions/runs/49375018711) | 5 | 0 | a1 Test (macOS) **infrastructure**: the runner could not resolve `index.crates.io`; a2, a3, a4 no runner; a5 green |
| soak-04 | `d36780cb` | [49375024304](https://github.com/GeoffreyChen777/cypher/actions/runs/49375024304) | 1 | 0 | — |
| soak-05 | `d36780cb` | [49375030387](https://github.com/GeoffreyChen777/cypher/actions/runs/49375030387) | 2 | 0 | a1 Test (iOS) no runner |
| soak-06 | `9fb3a043` | [49384238575](https://github.com/GeoffreyChen777/cypher/actions/runs/49384238575) | 2 | 0 | a1 Lint (macOS) no runner |
| soak-07 | `9fb3a043` | [49384243371](https://github.com/GeoffreyChen777/cypher/actions/runs/49384243371) | 3 | 0 | a1, a2 Test (macOS) no runner; a3 green |
| soak-08 | `9fb3a043` | [49384249051](https://github.com/GeoffreyChen777/cypher/actions/runs/49384249051) | 3 | 0 | a1, a2 Test (iOS) no runner; a3 green |

"No runner": cancelled after 15–38 min with no step started (the macOS and
`xcode-27` pools; twelve such cancellations over the eight runs, most when
several runs queued at once). **Result: all 8 runs end with every job green;
0 test failures in 8 × 11 jobs**, 1 infrastructure failure. Every job that got a runner passed, except the one DNS
failure. Per job: Test (Linux) 8/8 green, Test (iOS) 8/8 green, Test (macOS)
8/8 green (one only on its fifth attempt), Edge, Lint (Linux), Build (Linux), both Runtime sandbox jobs and
Scripts and workflows (with the new sleep check) 8/8 green.

Local stress (above) is the rest of the evidence: every fix here has an
injected before/after or a before/after stress count.

**Final-head soak (2026-12-15, `42b98a6f` = `74a03d57` + `cb649eb2`):** after
the owner approved pushing `42b98a6f` (step 1's SIGSEGV fix `cb649eb2`
cherry-picked onto `74a03d57` for the soak only; not on this branch) to
`cypher/no-flakes-soak-01…05`, ten dispatched `ci.yml` runs ran (paced at 3
concurrent runs to avoid macOS runner self-contention).

| branch | soak head | run | attempts | test failures | other |
|---|---|---|---|---|---|
| soak-01 | `42b98a6f` | [49509432892](https://github.com/GeoffreyChen777/cypher/actions/runs/49509432892) | 1 | 0 | Scripts and workflows: `check-doc-links.py` only (missing `linux-it-sigsegv.md` cited by cherry-picked `cb649eb2`) |
| soak-02 | `42b98a6f` | [49509436951](https://github.com/GeoffreyChen777/cypher/actions/runs/49509436951) | 1 | 0 | same `check-doc-links.py` only |
| soak-03 | `42b98a6f` | [49509440890](https://github.com/GeoffreyChen777/cypher/actions/runs/49509440890) | 2 | 0 | a1 Lint (macOS) no runner (0 steps); a2 Lint (macOS) green; same `check-doc-links.py` only |
| soak-04 | `42b98a6f` | [49513475812](https://github.com/GeoffreyChen777/cypher/actions/runs/49513475812) | 1 | 0 | same `check-doc-links.py` only |
| soak-05 | `42b98a6f` | [49514393164](https://github.com/GeoffreyChen777/cypher/actions/runs/49514393164) | 1 | 0 | same `check-doc-links.py` only |
| soak-01 | `42b98a6f` | [49514757903](https://github.com/GeoffreyChen777/cypher/actions/runs/49514757903) | 1 | 0 | same `check-doc-links.py` only |
| soak-02 | `42b98a6f` | [49517590972](https://github.com/GeoffreyChen777/cypher/actions/runs/49517590972) | 1 | 0 | same `check-doc-links.py` only |
| soak-03 | `42b98a6f` | [49518408125](https://github.com/GeoffreyChen777/cypher/actions/runs/49518408125) | 1 | 0 | same `check-doc-links.py` only |
| soak-04 | `42b98a6f` | [49518736864](https://github.com/GeoffreyChen777/cypher/actions/runs/49518736864) | 1 | 0 | same `check-doc-links.py` only |
| soak-05 | `42b98a6f` | [49521437243](https://github.com/GeoffreyChen777/cypher/actions/runs/49521437243) | 2 | 0 | a1 Test (iOS) + Test (macOS) no runner (0 steps); a2 both green; same `check-doc-links.py` only |

**Final-head soak result: 0 test failures across all 10 runs (100/100 non-doc-link
jobs green)** and only 3 no-runner cancellations total. Per job: Test (Linux)
10/10 green, Test (macOS) 10/10 green, Test (iOS) 10/10 green, Lint (macOS)
10/10 green, Lint (Linux) 10/10 green, Build (Linux) 10/10 green, Edge 10/10
green, both Runtime sandbox jobs (x64 and arm64) 10/10 green. Inside `Scripts
and workflows`, `actionlint`, `scripts/ci` unit tests (103/0),
`check-test-sleeps.py` (223 sleeps in 93 files), `check-production-profile.py`,
`test-linux-cli.py`, `test-landing.mjs`, and `test-check-linux-abi.sh` all
passed 10/10; the job failed only at `check-doc-links.py` because the throwaway
soak commit cherry-picked `cb649eb2` (whose code comments cite
`linux-it-sigsegv.md`) without step 1's report file. Because `check-doc-links.py`
stopped step 5, `Scripts and workflows` skipped `Test the installer on Python
3.8` and `Test the Pi runtime` on these 10 runs (on `cypher/no-flakes-2` itself,
`check-doc-links.py` passes, and `pi-runtime` passed 8/8 on `soak-01…08` plus
locally on `74a03d57` with `npm test` 859/0 and `driver.test.mjs` 89/89; the
only `pi-runtime` change after `9fb3a043` is `ee891407`).

Combined across both soak batches (earlier heads + final head): **18 dispatched
CI runs, 0 test failures** across Test (Linux) 18/18, Test (macOS) 18/18, Test
(iOS) 18/18, Edge 18/18, and Runtime sandbox x64/arm64 18/18.

Remote soak branches `cypher/no-flakes-soak-01…08` have been deleted from
`origin`.


### Gates (final tree)

`cargo fmt --all --check`; CI's headless clippy (`scripts/check.sh lint`'s
`cargo clippy --no-default-features` over the headless crates, all targets,
`-D warnings`): clean. Engine lib 577/0 (2 ignored), engine `it` 457/0
(5 ignored), every other headless crate's test binaries (48) clean in the
stress rounds above; pi-runtime `npm test` 860 (859 passed, 1 skipped, 0
failed); iOS `CypherTests` on a private iPhone 17 Pro / iOS 27.2 simulator,
Xcode 27.2: 964 executed, 7 skipped, 0 failures (CI pins Xcode 27.1; only
CI's iOS result is authoritative); `swift-format lint --strict` on the
changed Swift files clean; `scripts/ci` unit tests 103/0; the sleep check;
`python3 scripts/tests/check-doc-links.py`.

### Flakes other steps of this plan saw

Step 1 (`cypher/linux-it-sigsegv`) looped the whole `it` binary on Linux x64
and arm64 runners, on main `1d53fa62` plus its SIGSEGV fix, so **without this
branch's fixes**; its logs give names only ([49371545819](https://github.com/GeoffreyChen777/cypher/actions/runs/49371545819),
[49379267642](https://github.com/GeoffreyChen777/cypher/actions/runs/49379267642); count = failing rounds). Step 6
(`cypher/leftover-audit`) saw four in one loaded full run; step 4 one
pi-runtime test.

| test | seen | here | status |
|---|---|---|---|
| `bots::topics::the_close_pass_summarizes_and_catches_missed_decisions` | step 1 ×8 | 1/30 | fixed, `d35a1246` |
| `bots::topics::owner_topic_command` | step 1 ×5 | 0 in 45 + 60 + 18 whole-binary; injected 3/3 | **product race**, fixed `6f618861` (found by reading, proven by injection; table above) |
| `turns::command_signatures::the_host_runs_only_commands_device_trust_accepts` | step 1 ×4 | 1/75 | fixed, `bf1f64ad` |
| `turns::command_signatures::runs_launch_from_signed_records_not_the_row` | step 1 ×1, step 6 (1 of 10 alone) | 3/75 | fixed, `bf1f64ad` |
| `bots::network::a_push_room_is_pulled_on_nudges_not_every_minute` | step 1 ×2 | — | fixed on this branch by F2-3 (`66be0926`, the ack wait; it failed this way in step 2's own run); main lacks it |
| `bots::network::an_engine_start_pulls_every_room` | step 1 ×1, CI 12-13 | — | same, `66be0926` |
| `bots::network::the_owners_photo_reaches_connections_and_follows_changes` | step 1 ×2 | 0/66, then 1 in 15 `bots::network` runs | reproduced, not analysed: "timed out after 30 s waiting for the new photo reaches the connection" (Alice's changed photo, published by a new invite, never reached Bob's connection row) |
| `bots::work::approvals_gate_tainted_threads_and_others_sessions` | step 1 ×1 | 0/66 | probably fixed by F2-3 (`66be0926`): an earlier session (2026-11-28) traced it to the activity row read right after the approval row, the proxy F2-3 converted; which assert failed on the runner is not in its log |
| `bots::work::however_a_plan_ends_its_open_steps_end_with_it` | step 1 ×1 | 0/66 | seen on runners, not reproduced locally |
| `bots::work::plan_level::the_owner_changes_a_running_plans_level_in_every_session_at_once` | step 1 ×1 | 0/66 | seen on runners, not reproduced locally |
| `subagents::child_bridge::a_parent_between_turns_still_gets_the_question` | step 1 ×2 (also 3× in October) | 1 in 6 mixed whole-binary runs | reproduced: a torn read (below); the test waits for the written question, `76d7a4fc`; the product side is open |
| `subagents::child_bridge::child_question_is_forwarded_to_the_parent_and_answered_there`, `…::a_question_forwarded_into_an_ended_parent_stays_asking`, `…::parent_delete_cascades_to_children` | step 1 ×1 each | 0/66 | not reproduced locally; the first two read the forwarded question through the same helper as the reproduced one (torn read, `76d7a4fc`), all three used the thread-blocking waits (`57dd0b29`): probable, not shown |
| `turns::lost_runs::a_graceful_stop_while_asking_settles_the_run`, `…::a_quit_cut_short_is_settled_on_boot_and_its_question_answered` | step 1 ×1 each | 0/66 | seen on runners, not reproduced locally |
| `e2e::conversion::a_workspace_converts_as_a_unit_closed_topics_first` | step 1 ×1 | 0/66 | seen on runners, not reproduced locally |
| `bots::topics::idle_gap_starts_a_new_topic` | step 6 ×1 | 2/45, then 0/60; injected 1/1 | fixed, `4460fa6e` (table above) |
| `demos::turn_changes::every_round_records_what_it_changed` | step 6 ×1 | 0/45 | not reproduced (no message in step 6's report) |
| `turns::goals::a_goal_survives_an_engine_restart` | step 6 ×1, step 2 | — | fixed, `bf1f64ad` |
| pi-runtime `agy-driver` N2 hook timeout | step 4 | injected 3/3 | fixed, `ee891407` |

Step 1 notes most of its failures came under gdb or on the slower EPYC
7763 runners; the ones that did not reproduce here are the first thing the
final-head soak (Linux jobs) or another runner loop should show with
messages.

### Still flaky, or not shown fixed

- **Torn local reads of a chat doc: fixed for new entries and commands
  (`d3c628e5`), open for the other writers.** The segment writer's
  streaming updates and `set_command_status` (status, then resolution)
  still write in several operations outside the lock; their half states are
  partial streaming text or a status a moment before its resolution.
- `turns::command_signatures::runs_launch_from_signed_records_not_the_row`
  failed once more after `bf1f64ad`, in a heavy mixed run, as the step-2
  stress saw it originally: the host's **own** queued command rejected
  `reason=unsigned` (engine log, "after an untrusted record"). Not
  explained: `DocHost::queue_command` signs through `queue_signed_command`,
  whose entry is attached in one operation (the new `cypher-doc` test reads
  it torn 0 times in 20 runs), the trust is set before the first send and
  always signs, and no command writer removes a signature. Something else
  presented the drain an unsigned copy; a user would see a send rejected.
- `cypher-sync` `chat_client::tests::recovery::local_writes_during_a_backoff_go_over_https_without_redialing`:
  1 in ~20 crate-wide rounds, "6 dials in 4s under a write every 100ms; the
  backoff allows 5", on a paused clock. Not analysed (a paused clock should
  make this deterministic; something in the path runs on real time or
  another thread).
- `turns::custom_commands::a_custom_command_syncs_lists_and_runs_on_pi_and_claude`:
  1 of 6 whole-binary parallel runs ("timed out after 30 s waiting for the
  space on A": two engines over the mock registry server); 0 of 90 alone. Not
  analysed.
- The runner-only names in the table above.
- `sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile`:
  0 of 75 + 12 whole-binary runs here. Earlier sessions saw "the edge is
  unreachable" from its own stub server (2026-11-28/29, only in full parallel
  runs). Suspect (unproven): the auth client's 15 s HTTP timeout crossed on
  a stalled current-thread test runtime. Not changed.
- `auth::tests` ("three failed in one of six runs", 2026-12-09, no output
  kept): 0 of 90 alone and 0 of 32 whole-lib runs here. Not reproduced.
- iOS under load, local only (none failed in CI from 12-09 to 12-14):
  `MermaidTests.testCommonDiagramsDraw` ("Drawing the diagram timed out"
  against its 60 s render deadline at load 105–168), `SessionWindowTests`
  (agy round 6/7 fixed a livelock, `4490e7e2`, on main via #115; a timeout
  was still seen once on 12-14, base not checked), `NotificationNavigationTests`.
  Not investigated in this step.
- The ~40 unconverted sleep-then-assert sites (above): they pass falsely
  rather than fail, so they are not flaky in the census sense; the guard
  stops new ones.
- The Linux `it` SIGSEGV belongs to the `cypher/linux-it-sigsegv` step
  (fixed there, `cb649eb2`); not worked on here, and not on this branch.

### Where the brief was wrong (step 2c)

- "Keychain `-25299` … find which test via `gh run list` on recent ci.yml
  runs": no CI run has it; it was a local run in another session.
- `an_engine_start_pulls_every_room` at `network.rs:1052` was already fixed on
  this branch (F2-3, `66be0926`); the CI failure was on main, which does not
  have the branch yet. The same holds for the 12-14 F3-1 failure and the 12-13
  room-liveness one: main fails tests this branch already fixed.
- "one more topics test (see the doc)": `hard_size_rolls_at_turn_end` was
  already fixed on main by PR #115.
- `auth::tests` and `local_profiles` did not reproduce under load here; the
  whole-lib stress found two other groups instead (previews, model service).
- The `child_bridge` failures of 12-13 08:03 (three runs) look like a flake in
  the run list but were a real break, fixed by `ab72bfcc`.
- Step 6's `runs_launch_from_signed_records_not_the_row` and
  `a_goal_survives_an_engine_restart` were already fixed on this branch
  (`bf1f64ad`) when they were handed over; step 1's two `bots::network`
  names were fixed by step 2 (`66be0926`): those rounds ran on main.
- The soak plan (push the final head to new or existing soak branches and
  dispatch) needed the owner's approval at the push; see
  [Soak](#soak-step-5).

## Guards (step 4)

The plan as written in step 1. Done in step 2c: the first item (see
[Guard (step 4)](#guard-step-4) above); the rest are not done yet.

- A sleep/timer lint for test code (Rust `sleep(` in tests, Swift `Task.sleep`
  in CypherTests, `setTimeout` in JS tests) with an allowlist file whose count can
  only go down.
- Make `wait_for`/`waitUntil` the only waits (a lint for local `wait_*`/`eventually`
  helpers), each failure printing the last observed state.
- A scheduled (nightly) dispatched CI run of every job, plus a "flake report" step
  that lists attempt-1 failures of runs that passed on rerun, so reruns stop being
  invisible.
- A rule in the PR template: a rerun of a failing test job links an issue/fix-list
  item for that test.
- Run `CypherUITests` (or a smoke subset) in the scheduled run so UI-test flakes
  are seen instead of deleted.

## Where the brief was wrong

- The orchestrator's counts were right. One nuance: 2 of the 12 failed runs since
  PR #67 were macOS runners that never started, and 1 of the 14 reruns followed a
  green run.
- "`testCommentTakesTheSelectedCodeWithoutLineNumbers` was addressed in PR #67 by
  waiting for highlighted rows": it waits for the worker's **cache** count
  (`cachedFiles > 0`), not for highlighted rows in the DOM; that proxy is the
  reason the fix only narrowed the race.
- Step 3 (iOS): F3-4's suggested fix ("drive the give-up from the test clock,
  the backoff on `clock`") does not apply: the checkpoint fetch retries with no
  backoff on any clock; the CI failure was an 11 s process stall against a
  Date-based 10 s poll that never re-checked. F3-7's suggestion (turn animation
  off) would remove what those tests test; kept. F3-2's mechanism did not
  reproduce locally under four injected interleavings; the fix rests on
  SwiftUI's own warning present in all four CI logs. The F3-1 brief placed the
  rows' replacement on "highlighting arrives"; more precisely any forced render
  rebuilds them (`innerHTML`), and a virtualized view applies the highlight a
  frame or more after the worker's cache holds it.
