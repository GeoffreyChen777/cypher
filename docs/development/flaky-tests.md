# Flaky tests: census, causes and the fix list

Written 2026-12-06 as step 1 of the "No more flaky tests" plan. Steps 2 (Rust,
desktop, Edge, scripts) and 3 (iOS, including the diff renderer) work from the
[fix list](#v-fix-list); step 4 adds the [guards](#guards-step-4); step 5 proves
the result on dispatched CI runs. The rule for every item: fix the cause, never
hide it with retries, quarantine or a longer timeout alone.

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
- **F2-3 Proxy waits in engine tests.** `28bfd8f0` fixed one; find the rest:
  every `wait_for(..)` followed by an `assert!` on a different field written by
  a later step. Rule: wait for the asserted condition itself. Also make
  `support::wait_for` failures print the last observed value (`wait_for_some`
  with a `Debug` probe), so a CI failure explains itself.
- **F2-4 Sleep-then-assert-absence.** Replace each "sleep N ms then assert nothing
  happened" in `crates/engine/tests/it/{turns/turn_quiesce,bots/work,bots/network,
  bots/routines}.rs`, `crates/sync/src/chat_client/tests*.rs`,
  `crates/sync/tests/registry_transport.rs`, `crates/engine/src/device_trust/tests.rs`
  with either a paused tokio clock (`tokio::time::pause` + `advance`, where the
  product timer is a tokio timer) or an explicit "processed up to X" barrier
  (wait until the engine has handled the later marker event, then assert the
  absence). Count before/after from `target/flakes/audit-rust-sleep-tests.txt`.
- **F2-5 Shared process state.** Move `CYPHER_GITHUB_CLIENT_ID` in
  `crates/engine/src/git/github/tests.rs:561-576` to an injected config (the
  engine lib tests share one process); check fixed ports and fixed temp names
  from `audit-ports.txt` / `audit-fixed-paths.txt` and make them ephemeral /
  `tempfile`.
- **F2-6 Known open product gaps from PR #67.** `delete_routine`: a run queued
  but not started, and a delete issued on a non-host device; `RunLoop::finish`
  calls `remove_run` then an unguarded `set_status(final)` (a new run dispatched
  between them is marked Idle). Each: injected-interleaving test, then the fix.
- **F2-7 Hand-rolled rigs and waits.** Fold the 23 local `wait_*` helpers and the
  `rig`/`assemble` fixtures that skip `support::test_engine` into the shared
  support (one budget, one diagnostic format, nightly-pass hold, interrupt-ends-
  stream). Custom `impl Harness` fixtures (session_forks, session_migration,
  device_routing, context_recovery) get the interrupt-ends-stream behaviour.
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
- **F3-2 NavigationChrome pop never settles.** First prove the mechanism: make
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

## Guards (step 4)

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
