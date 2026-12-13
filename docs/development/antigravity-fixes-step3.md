# Antigravity fixes, step 3: N3, the permission-control warning, the tier, the vectors

Branch `cypher/antigravity-fixes` (worktree `cypher-antigravity-fixes`), on top of step 2's `e1d8c459`.
Commit only: nothing pushed, tagged or opened as a PR. Design notes: `docs/design/runtimes.md` §16.

| sha | item |
|---|---|
| `8ca32aed` | N3: a run refused before any turn began never re-dispatches its steers |
| `e1340281` | vectors: policyAsk kinds are `access`; proto, harness and desktop tests refuse other kinds |
| `b7fa5e66` | tier: read the tier object agy really sends |
| `527761fd` | permission-control warning: engine status field + desktop Settings, picker, composer |
| `deee910b` | permission-control warning on iOS; iOS vector-kind check |
| (this commit) | design §16 + this report |

## N3: refused runs re-dispatched their steers in a loop

**Root cause.** When a run ends, its exit drain (`run_task.rs` `finish` → `redispatch_orphans`)
re-dispatches every steer the run accepted but never confirmed with a `Steered` boundary. It does
this one steer at a time. A run refused at start (agy with permission control off) had taken steers
in while it was starting. The first re-dispatch started a new run. The *remaining* steers were then
routed into that new run as its own steers. It was refused at once and orphaned them again. So every
message produced one refused run and one error card: 10 re-dispatches and 8 identical cards, live.

**Fix (all runtimes, engine only).** A run that ends errored with no sign of a turn (no
`SessionStarted`, no `Steered`, no agent output; only `Error`/`Notice`/`Done` plus projections and
`AvailableCommands`) does not re-dispatch its steers. Their messages stay in the chat, above the one
refusal card, and the chat ends Errored. A run that started and then died mid-turn still re-dispatches
its unconfirmed steers.

**Failing-first test.** `crates/engine/tests/it/turns/refused_start.rs`:
- `a_run_refused_at_start_never_re_dispatches_its_steers`: before the fix it failed with
  `left: 2, right: 0` re-dispatches. It also checks for exactly one error card, the chat ending
  Errored, and all three messages still in the transcript.
- `a_run_dying_mid_turn_still_re_dispatches_its_unconfirmed_steer`: new. No positive re-dispatch
  test existed before; there was only `steer_ledger`'s negative one. It passes before and after.

## Settings warning: agy chats need permission control on

**Root cause.** The driver refuses every agy start while Cypher's permission control can't enforce
(4c5f52da, intended). No client knew that state before a send, so the owner learned it only from a
turn error.

**Fix.**
- **Engine:** `GetAntigravityStatus` now includes `permissionControl` (`on` | `off` | `unavailable`).
  It is computed from the same two facts the driver checks: `permissions.json` `enabled`, and the
  Runtime extension plus `landstrip doctor`.
- **Desktop:**
  - Settings → Agents → Antigravity gets a "Permission control" row.
  - The model picker shows a line under Antigravity's list, but only for a chat that is not on agy yet.
  - The composer shows a status line on an agy chat, or on a pick onto agy.
  - Each has "Open Permissions", which opens Settings → Permissions for that device (a new
    `OpenPermissionSettings` action from Settings; picker/composer events carry the device).
  - Neutral ink, said once, no frames.
- **iOS:**
  - The phone asks the host's `GetAntigravityStatus` when the host offers agy models.
  - The same line appears above the composer of an agy chat, a new chat picked onto agy, and under
    the picker's Antigravity group (for a chat not on agy yet).
  - Its "Permissions" button opens that host's Permissions sheet; `PermissionSettingsView` now
    takes a device.
- **Shared text:**
  - off: "Antigravity chats start only while permission control is on: Cypher decides every
    Antigravity tool call."
  - unavailable: "Antigravity chats can’t start on this device: its permission control can’t
    sandbox here."

**Tests.**
- Engine: `rpc::antigravity::permission_control_follows_the_drivers_start_rule` plus the wire-key
  list. These were written before the code, so the first run was a compile failure, not an assertion
  failure.
- Desktop: `settings::antigravity::the_permission_control_line_shows_only_when_agy_cant_start`.
- iOS: `AntigravityTests.testThePermissionControlNoteShowsOnlyWhenAgyCantStart`.
- **Not tested:** the picker and composer rendering paths (the gpui and SwiftUI views). They were
  never seen on screen (no screenshots; see "left for step 4").

## tier: `AgyStatus.tier` was always null

**Root cause.** agy 1.5.25 sends the tier with `session/new` as an object:
`_meta.antigravity.tier = {name: "Antigravity Starter Quota", id: "free-tier", upgradeUri}`.
The recorded frames are in `agy-acp-v1.json` `handshake[1]`. The driver forwards that object
unchanged as `agyModels.tier` (`pi-runtime/agy-driver/driver.ts:840`). Rust read `tier` only as
a string (`frame.get("tier").as_str()`) in both `rpc/antigravity.rs` and `agy/wire.rs`, so the
value was always null. No test noticed, for two reasons:
- the vector's `agyModels` row carried `"tier": "free-tier"`, a string;
- so does the fake agy (`pi-runtime/agy-driver/fake-agy.mjs:252`).

**Fix (Rust only; no driver change needed).**
- `agy::agy_tier` reads the object, and also the plain string.
- Settings shows the name: "Signed in · Antigravity Starter Quota".
- Model rows keep the id: "Antigravity · free-tier", which is also the phone's picker detail.
- The vector's `agyModels` row now carries the recorded object.

**Failing-first tests.**
- `rpc::antigravity::a_probe_answer_folds_into_the_status` with the object form. Before the fix it
  failed with `left: None`.
- `crates/harness/tests/agy.rs` `the_tier_agy_sends_reaches_the_model_rows`. It ties the vector row
  to the recorded `session/new` reply. Before `agy_tier` existed it failed as a compile error.

**For step 2 (driver; not touched here).** The fake agy should send the real object shape, and
`driver.test.mjs:588` (`assert.equal(models.tier, "free-tier")`) should then check the object.
Nothing breaks if this is left: Rust reads both forms.

**iOS shows the tier only as the picker detail.** The phone has no Antigravity settings page:
by design §Q7 the phone doesn't manage agy.

## Vectors: `policyAsk` kinds

**Root cause.** The two permission asks in `agy-acp-v1.json` carried `write` and `read`, which are
not proto kinds. The driver sends `access`: `PERMISSION_KINDS` in `driver.ts:152` is applied at
`:275`. The harness test then *pinned* the wrong data. It counted the two refusals and rewrote the
kinds to `access` before replaying the lines.

**Fix.** Both rows now say `access`. Step 2 had not touched the file at the time, so nothing was
redone or overwritten. Each layer now holds the vector to the rule:

- **Proto:** `every_agy_permission_ask_names_a_proto_kind` (strict `UserInputQuestion` decode of
  every policyAsk, plus `write`/`read`/`edit`/`""` refused).
- **Harness:** `every_vector_request_decodes_and_a_foreign_kind_is_refused`; the replay no longer
  rewrites kinds.
- **Desktop:** `composer::tests::agy_permission_asks_in_the_vectors_decode_on_the_desktop` (new;
  there was no desktop test reading this file).
- **iOS:** `testAgyQuestionsAndAsksUseTheAskPath` now requires every ask's kind to be in
  `PermissionPrompt.kinds`.

**Failing-first.** The proto and harness tests failed on the old file. The desktop and iOS tests
were first run after the fix, so I did not see them fail. The desktop one decodes with the same
strict proto type that failed in the proto test. The iOS one is a plain set check that `write`
fails.

## Gates (2026-12-10, ~23:10–23:15 UTC, at `deee910b`)

| gate | result |
|---|---|
| `cargo fmt --all --check` | clean |
| clippy engine + harness + ui + proto, all targets, `-D warnings` | clean |
| cypher-proto + cypher-harness (all targets) | 429 passed, 0 failed |
| cypher-engine lib | 544 passed, 0 failed, 2 ignored |
| cypher-engine `it` (sandbox) | 439 passed, 6 failed, 5 ignored; the 6 are `repos_diffs_terminals` ×5 + `terminal_stream_proxies_over_the_relay` |
| …those two groups rerun outside the sandbox | 26 passed, 0 failed |
| …`turns::antigravity` + `refused_start` + `steer_ledger` | 15/15 |
| cypher-ui | 1369 passed, 0 failed, 1 ignored |
| iOS `CypherTests` on `agy-ios-3b` | 899 run, 3 skipped, **1 failed**: `NavigationChromeTests.testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop` ("Timed out waiting for the navigation to settle", in the cold full run); rerun alone: 2/0. Not touched by this step, not in the flaky-test census (`flaky-tests.md`, on the `cypher/no-flakes` branch, not on this one), not fixed here. AntigravityTests 8/8. |

Logs: `target/agy3-it.log`, `target/agy3-it-outside.log`, `target/ios-agy3-test.log`, `target/ios-agy3-nav.log`.

## Facts in the brief that turned out wrong

- **"If filling the tier requires a driver change…": it didn't.** agy does expose the tier, and the
  driver already forwards it. The bug was Rust reading only a string, hidden by a vector row and a
  fake agy that both used a string agy never sends.
- **"Show the tier in Settings on both clients" and "the iOS Antigravity settings": iOS has no
  Antigravity settings.** The phone doesn't manage agy (design §Q7). The tier shows there as the
  picker row's detail, and the warning sits in the picker and the composer.
- **"Keep/extend a test for a run that really died mid-turn": no such test existed.** There was only
  `steer_ledger`'s negative test (a confirmed steer is never re-dispatched). I added the positive one.
- **"A configuration/precondition refusal, not a crash": the engine can't tell the two apart.** Both
  arrive as `Error` + `Done {errored}` with no `SessionStarted`. The fix treats every run that ended
  errored before any turn began the same way. Consequence: steers queued behind a **transient**
  pre-start crash are no longer re-dispatched (their messages stay, with the crash card). Before,
  they cascaded exactly as in N3 whenever the crash repeated.
- **"The proto, desktop and iOS vector tests": there was no desktop test reading `agy-acp-v1.json`,
  and iOS decodes `permission.kind` as a free string.** An invalid kind never fails decoding on the
  phone, so the iOS test now checks the kind against an explicit set (`PermissionPrompt.kinds`).
- **"Move the derived data aside within this worktree": the sandbox refuses a rename inside
  `target/`.** I used a fresh `target/ios-unit-tests-agy3`. The old `target/ios-unit-tests-agy`
  (pointing at the old worktree) is left as it was.
- **xcodebuild doesn't run as typed on this Mac:** the active developer directory is the Command Line
  Tools. Each run needs `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.

## Not done / left for step 4

- **Nothing was seen on screen.** No screenshots, and the Dev App was not rebuilt or restarted.
  `agy-desktop` runs the old worktree's build, and restarting it is a step-4 action on a shared
  instance. To check live:
  - Settings row, picker line and composer line with permission control **off**, and that each
    "Open Permissions" lands on that device's Permissions page.
  - Turning control on removes all three lines; the picker and composer re-ask when the Antigravity
    rows reload.
  - The phone's line and its Permissions sheet.
- **Live N3:** with control off, send one message and then two quick follow-ups on an agy chat.
  Expect one refusal card, no "re-dispatching steer" lines in the engine log, and the chat Errored.
- **Live tier:** Settings → Agents → Antigravity → Check should read "Signed in · Antigravity Starter
  Quota". The picker detail should read "Antigravity · free-tier".
- **Unchanged edge case:** the startup retry (`spawn_startup_retry`) still drops a dying first run's
  steers without re-dispatching them, because it removes the run without draining its ledger.
  Not part of N3.
- **NavigationChromeTests** load-timing failure (above).
- **For step 2:** the fake agy's and `driver.test.mjs`'s string tier (above).
