# Antigravity fixes: report 2 (step 4 of the fixes plan)

- **Branch:** `cypher/antigravity-fixes`, worktree `cypher-antigravity-fixes`. It is `cypher/antigravity`
  @ `07fe049b`, plus the merge of origin/main 0.4.12 (`f073f5ea`), plus the fixes below.
- **Commit only.** Nothing was pushed or tagged, and no PR was opened.
- **Written:** 2026-12-11, 00:00–01:55 UTC.
- **Earlier reports:**
  - first report: `docs/development/antigravity-report.md` (head `07fe049b`);
  - step reports: `docs/development/antigravity-fixes-step2.md` (`f7ab48a8`) and
    `docs/development/antigravity-fixes-step3.md` (`1f476156`);
  - phone leg: `docs/development/antigravity-phone-leg.md` (`8bb6cbe1`).

## Commits since `07fe049b`

`git log --oneline 07fe049b..HEAD`, oldest first. The 0.4.12 commits that came in with the merge are
left out.

| sha | what |
|---|---|
| `f073f5ea` | merge origin/main (Cypher 0.4.12); no conflicts |
| `e1d8c459` | N1: the steer boundary falls at agy's next model call (driver mapper) |
| `8ca32aed` | N3: a run refused before any turn began never re-dispatches its steers (engine, all runtimes) |
| `e1340281` | vectors: policyAsk kinds are the driver's `access`; proto, harness and desktop tests refuse other kinds |
| `b7fa5e66` | tier: read the tier object agy really sends |
| `527761fd` | permission-control warning: engine `AgyStatus.permissionControl` + desktop Settings, picker, composer |
| `deee910b` | the same warning on iOS; the iOS vector-kind check |
| `1f476156` | step 3 docs: `runtimes.md` §16 and the step-3 report |
| `18013f3b` | N2: the owner decides inside the hook, so a Deny reaches the model; plugin 1.0.2 (hook timeout 24 h) |
| `bc85348f` | R4: agy's read-only tools are decided as Pi's reads; vector `toolKinds` rows |
| `de9fa1dd` | N5: Cypher's subagent tool on agy chats (`agy-driver/subagents.ts`) |
| `a1c59310` | the agy driver tests no longer inherit the running chat's `CYPHER_*`/`PI_*` env |
| `dce729e8` | Runtime packaging: staged scratch under `OUT_DIR`, `KEEP_STAGE` |
| `f7ab48a8` | step 2 report |
| `8bb6cbe1` | step 4a phone-leg report |
| (this commit) | this report |

## Findings: fix and root cause

I checked each item against the code at the commit named, not only against its message.

- **N1: steer split mid-sentence** (`e1d8c459`).
  - *Root cause:* agy answers the interrupted `session/prompt` with `end_turn` at once (~11 ms), but the
    model call that was streaming carries on, and agy reads the queued steer only at its *next* model call.
    The old mapper drew the boundary on arrival of the reply.
  - *Fix:* `agy-driver/mapper.ts` holds `Steered` until the call that was streaming has ended (a non-zero
    `usage_update`) and the next call shows its first output. The boundary also falls at the turn's end.
  - *Tests:* the fake agy now streams across a steer the way agy does; the tests fail on the old mapper.
- **N2: Deny on an agy card ended the turn with no model text** (`18013f3b`).
  - *Root cause:* a rejected ACP `session/request_permission` is agy's "user rejected this step"
    (PolicyGuardian), which ends the turn. A hook deny only fails the call, and the model reads the reason.
  - *Fix:* the hook now waits for the owner's answer (the same record `canUseTool` reads) and answers
    `auto_approve` or `deny`, with the policy's own reason.
  - *Fail-closed:* the wait ends before agy's hook timeout, read from the installed plugin's `hooks.json`
    (`hookBudget`), and a closed hook connection withdraws the question. Layer 4 needs Cypher's allow, not
    just a record.
  - *Plugin 1.0.2:* raises the `PreToolUse` timeout from 600 s to 86400 s.
- **N3: refused starts re-dispatched their steers in a loop** (`8ca32aed`).
  - *Root cause:* `run_task.rs` `finish` → `redispatch_orphans` re-dispatched unconfirmed steers one at a
    time. Each one started a new run, which was refused at once and orphaned the rest again.
  - *Fix:* `turn_began` is tracked per run. A run that ends Errored with no `SessionStarted`, no `Steered`
    and no agent output does not re-dispatch (`run_task.rs:1255-1266`).
  - *Tests:* `crates/engine/tests/it/turns/refused_start.rs`, one negative case and one positive case.
- **R4: read-only agy tools force-asked** (`bc85348f`).
  - *Fix:* `list_dir`, `grep_search`, `find_by_name`, `view_file_outline` and `view_code_item` (names taken
    from agy's binary) go into the policy table as Pi's `ls`/`grep`/`find`/`read`. `code_search` and
    `read_terminal`, and any other unknown tool, still ask.
  - *Vector:* 8 `toolKinds` rows in `agy-acp-v1.json`, each with a policy category.
- **N5: no Cypher subagent tool on agy chats** (`de9fa1dd`).
  - *Fix:* `agy-driver/subagents.ts` wires the shared `subagents()` (`tools/subagent.ts`) into the driver's
    Cypher MCP server: `subagent`, `send_message`, `reply_message`, plus `deliver()` for background results.
  - *No Rust change:* the agy spawn already passes the engine socket, the chat id and the client module.
- **Tier: `AgyStatus.tier` was always null** (`b7fa5e66`).
  - *Root cause:* agy sends `_meta.antigravity.tier` as an object `{name,id,upgradeUri}`; Rust read only a
    string. A vector row and the fake agy both used a string, which hid it.
  - *Fix:* `agy::agy_tier` reads both forms.
- **Warning: agy chats need permission control on** (`527761fd`, `deee910b`).
  - *Root cause:* the driver refuses every agy start while the policy can't enforce (intended, since
    `4c5f52da`), but no client could know that before a send.
  - *Fix:* the engine status gets `permissionControl` on|off|unavailable, computed from the same facts the
    driver checks.
  - *Desktop:* a Settings row, a picker line and a composer line, each with "Open Permissions".
  - *iOS:* a composer/picker line and a Permissions button.
- **Vectors** (`e1340281`).
  - *Root cause:* the two policyAsk rows in `agy-acp-v1.json` said `write`/`read`, which are not proto
    kinds; the driver sends `access`. The harness test rewrote the kinds instead of failing.
  - *Fix:* both rows now say `access`, and strict checks were added to proto, harness, desktop and iOS.
- **Packaging** (`dce729e8`; step 2's write-up).
  - *The approval prompt* ("touches `ios-chat2-heal`") comes from the permission library's runtime-operand
    rule (`pi-runtime/policy/core.ts` ~4219). It matches the script's runtime-only `rm -rf "$STAGE"`-style
    paths against other chats' recorded worktrees. Chat b6000df8's ledger still records the deleted
    `ios-chat2-heal`.
  - *Not fixable from the script.* The real escape that was found (the permissions e2e wrote scratch into
    `~`) is fixed: scratch now goes under `OUT_DIR`.
  - *Package:* `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64`, rebuilt by step 2. The orchestrator
    checked that its agy-driver and agy-plugin (1.0.2) match `a1c59310`. I did not repackage.

## Gates

| gate | commit | result |
|---|---|---|
| `cargo fmt --all --check` | `18013f3b` | clean |
| clippy, engine + harness + ui + proto, `--all-targets -D warnings` | `18013f3b` | clean |
| cypher-proto + cypher-harness | `18013f3b` | 429 passed, 0 failed |
| …again, after R4 changed `agy-acp-v1.json` | `de9fa1dd` | 429 passed, 0 failed |
| cypher-engine lib | `18013f3b` | 544 passed, 0 failed, 2 ignored |
| cypher-engine `it`, in the sandbox | `18013f3b` | 439 passed, 6 failed, 5 ignored. The 6 are `repos_diffs_terminals` ×5 + `terminal_stream_proxies_over_the_relay` (pty/FSEvents, sandbox only) |
| …those two groups, outside the sandbox | `18013f3b` | 26 passed, 0 failed |
| …`antigravity` + `refused_start` + `steer_ledger` | `de9fa1dd` | 15 passed, 0 failed |
| cypher-ui | `18013f3b` | 1369 passed, 0 failed, 1 ignored |
| cypher-ui | `de9fa1dd` | 1369 passed, 0 failed, 1 ignored |
| iOS `CypherTests`, sim `agy-ios-3b` F6C6C50A, fresh derived data `target/ios-unit-tests-agy4` | `8bb6cbe1` | **899 run, 0 failures, 3 skipped**, `** TEST SUCCEEDED **` (`target/ios-agy4-test.log`) |
| pi-runtime full `npm test` (41 files, `--test-timeout=120000`, `CYPHER_*`/`PI_*` unset, sandbox) | `8bb6cbe1` | **740 tests: 739 passed, 0 failed, 1 skipped** (91 s) |
| `agy-driver/driver.staged.test.mjs` | `8bb6cbe1` | **2/2** against the step-2 package (`CYPHER_PI_RUNTIME_STAGE=<package>`, its own `bin/node`). My first run failed 0/1 only because my env scrub also unset `CYPHER_PI_RUNTIME_STAGE` |
| orphan check (`hang.mjs`/`gate.sh`, 20 s after) | `8bb6cbe1` | **0** after both runs |

- **Rust/iOS coverage at HEAD:** nothing after `de9fa1dd` touches `crates/`, `protocol/` or `apps/`
  (checked with `git diff --stat de9fa1dd HEAD`).
- **Step 2's own counts:**
  - full `npm test`: 740 tests, 739 passed, before `a1c59310` (the one failure was the env leak);
  - agy driver + mapper: 96/96 after it;
  - packaging staged suites: 552/0.
- **Logs:** in my scratchpad (`gates.status`, `gates2.status`, `*.log`) and `target/ios-agy4-test.log`.

## Live checklist

- **Rig.** Dev instance `agy-desktop` (engine + UI `target/debug/cypher`, built at `18013f3b`; Rust is
  unchanged since). Project `agy-scratch` = `~/.cypher/worktrees/cypher/cypher-antigravity/target/agy-desktop-project`
  (old worktree; only read, never changed). agy 1.5.25, model `gemini-4-hydrogen`, thinking Low (one turn
  ran at High, see "facts" below). No AI credits, no paid model.
- **Screenshots.** In `~/.cypher-development/local-ui-agy-desktop/capture/`.
- **Status words:** **seen** = watched on screen or in the engine log, live; **tested-only** = automated
  tests only; **not done**.
- **Which Runtime ran each check.** This matters for what the results prove.

| checks | Runtime | driver/plugin commit |
|---|---|---|
| (5), (6) | the pre-step-2 package `target/package/…1.5.2.8…` (as built at 22:27) | plugin 1.0.1, driver before `18013f3b` |
| (1), (2), (8), (9), (11), and the (7) items | **my scratch stage**: an APFS clone of that package with `git archive`'d `agy-driver/*`, `agy-plugin/*` and `claude-driver/claude-host.ts` copied over | `18013f3b` (N1+N2), and from 00:11 `bc85348f` (R4) |
| (3), and the restart left for the owner | the verified step-2 package `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` | `a1c59310` (incl. N5), plugin 1.0.2 |

The scratch stage is at
`/private/tmp/claude-501/-Users-administrator--cypher-worktrees-cypher-cypher-antigravity-fixes/14efec0f-28f3-4a68-b0c8-03c9feda9717/scratchpad/stage-head/`.

| # | check | status | evidence |
|---|---|---|---|
| 1 | N1: steer mid-answer lands after the answer's last sentence | **seen** | `s5-31`…`s5-33`. The steer was sent ~9 s into a 50-sentence answer. The final transcript has the steer bubble after "…essential to life." (the last sentence), then "STEERED-THREE." While streaming (`s5-32`), the *pending* bubble sat under a half-written item 48 until the boundary arrived (see "still open"). Earlier tries: `s5-26/27` (the answer had ended before the steer, so it was a plain send) and `s5-28…30` (the steer arrived during thinking; the boundary came before any text and the answer obeyed it). |
| 2 | N2: Deny an out-of-project write and a `.env` read | **seen** | `s5-23` card "Writes outside the project" → Deny → `s5-24` "Step 1 was denied…" and the turn went on. Card "Reads a sensitive file" (`**/*.env`) → Deny → `s5-25` "Step 2 was denied… DONE." `~/agy-n2-outside.txt` was not written (checked with `ls`). The phone did the same in (10). |
| 3 | N5: an agy chat starts a Cypher subagent and gets its answer | **partly seen** | `s5-62` (package `a1c59310`). The agy chat had `mcp_cypher_subagent` and called it, and the engine started a child "actor" chat. The child ran on **Pi** (no parent model is passed, even though the prompt asked for the agy model) and died at start with `Tool "goal_complete" conflicts with …`. That was my rig: the dev instance's Pi `settings.json` listed the extensions of two Runtime dirs, see "facts". So **the child's answer was not seen**; tested-only beyond the tool call (step 2's fake-engine tests). |
| 4 | R4: grep/list in the project runs without asking; out-of-project or unknown still asks | **tested-only** (driver tests + vector rows) | Live (`s5-38`, `s5-39`) the model used `run_command` (`ls`, `rg`), not agy's own tools. Asked to use `list_dir`/`grep_search` by name, it answered that they "are not an available tool in this session". So R4's new rows can't be reached through `gemini-4-hydrogen` in `agy acp`. What was seen: an in-project `ls` ran without a card. The out-of-project `ls` and `rg` were stopped by the sandbox ("operation not permitted"), not by a card. |
| 5 | N3: control off, send + 2 quick steers | **seen** | `s5-02`, `s5-03c`. Engine log: `run refused before any turn began; its steers are not re-dispatched … steers=2`, and no `re-dispatching steer` lines for that run. All three messages stay in the transcript. **But one refusal shows two identical error cards** (Error event + `Done.error`, `agy-driver/mapper.ts:326-329`; the Claude harness does the same), not one. |
| 6 | Settings warning (row, picker line, composer line, Open Permissions) while off; gone when on; tier | **seen**, except the picker line | Off: Settings row `s5-05`; composer line `s5-01`/`s5-09`; "Open Permissions" opens Settings → Permissions (`s5-07`). On: Settings row gone (`s5-14`). The composer line **stayed** after control went on (`s5-13`, `s5-16`) until the picker reloaded the agy model list (gone in `s5-17`). Tier: "Signed in · Antigravity Starter Quota" in Settings (`s5-06`), "Antigravity · free-tier" in the picker (`s5-10`). **Picker line not seen:** in a new chat, clicking the Antigravity tab picks that runtime, so the "not on agy yet" condition never holds. This instance has no non-agy chat, and I didn't spend a Claude turn to make one. |
| 7 | regressions | **partly seen** | Stream, title and auto-title seen throughout (e.g. "File Access Permission Ha…"). **Usage: not looked at.** **Stop < 1 s: seen** (`s5-35` → `s5-36`, the R1 hang). **Resume after an engine restart: not done** (the restart at 01:19 came after the instance had stopped by itself, see "still open"). **Fork: seen** (`s5-55`, `s5-56`; the fork answered from the parent's history). **agy↔Claude hand-off: not done** in this round (seen in report 1); the Pi leg (9) was done instead. **Question card: seen** (`s5-48`). **Fail-closed with an unreachable socket: seen** (`s5-57`): chmod 000 on `$TMPDIR/cy-agy-wx24Ls` gave the hook deny "the chat's driver is not reachable (EACCES)"; restored to 700. |
| 8 | R1: the hook bridge crashing or hanging inside agy | **seen** | I swapped the stage's `agy-driver/hook-bridge.mjs` (the plugin's `$CYPHER_AGY_HOOK`) for a crash or hang variant, then restored it (identical to HEAD, `cmp`). **Crash:** denied with "the permission bridge did not answer" (`gate.sh`); the read never ran (`s5-34`). **Hang:** the call stayed pending and never ran for 40 s (`s5-35`); Stop ended the turn in < 1 s with "Read 1 file · 1 failed", and the `gate.sh`/bridge processes were gone (`s5-36`). Without Stop, the turn would wait for agy's hook timeout: 24 h with plugin 1.0.2. |
| 9 | Pi → agy → Pi hand-off | **seen** (mock Pi provider) | Provider `mockpi` (`SavePiProvider`, base URL `http://127.0.0.1:27699/v1`), served by a scratch Anthropic-API mock. Pi turn (`s5-42`) → picked Gemini 4 Hydrogen → agy answered "PELICAN-42" with "Continued on Antigravity…" (`s5-44`; engine log `handing the chat off … to="antigravity"`) → picked mock-pi-1 again → the mock's request held Pi's own two earlier turns plus `<cypher-handoff>` with the agy Q/A "PELICAN-42" (request log). |
| 10 | phone leg (session 4a) | **seen** (4 sub-checks) | `docs/development/antigravity-phone-leg.md` (`8bb6cbe1`). Sim agy-ios-3b, dev instance `agy-phone` + local wrangler Edge. Seen: send from the phone to an agy chat (gemini-4-hydrogen · Low); the permission card on the phone; Once → file written + answer; Deny → no file, the turn went on, the model said it was denied (N2 holds on the phone). Screenshots `s5-phone-01…11.png`. Not checked: Always / Deny-and-stop, a paired encrypted link, push. |
| 11 | R7: `set_model` across thought levels, and a multi-select question | **seen** (UI level) | Multi-select: "Pick any that apply" card, ticked red + blue → "You picked: red and blue." (`s5-48`…`s5-50`). Thought level Low → Medium mid-chat, then a turn: answered with context ("OK red, blue", `s5-52`), then back to Low (`s5-53`). That agy itself applied Medium was **not verified** (the driver's decision log is stderr, which the engine keeps only at debug level). |

## Facts in the brief that turned out wrong

- **The branch.** The plan named `cypher/antigravity`. Everything is on `cypher/antigravity-fixes` in
  worktree `cypher-antigravity-fixes`. The old branch/worktree stays at `07fe049b`.
- **"`agy-desktop` may be running from the old worktree": it was not running at all** at 23:48. The only
  running dev instance was 4a's `agy-phone`, from this worktree's `target/debug/cypher`.
- **"Restart it from this worktree with the staged Runtime; fine for these two checks": not without
  breaking Pi.**
  - The instance's Pi `agent/settings.json` keeps absolute extension paths. The engine only *adds* the new
    Runtime dir's entries (`register_extension`, `crates/engine/src/pi/runtime.rs:855`).
  - So every change of `CYPHER_PI_RUNTIME_DIR` (old worktree → this worktree → my stage → the package)
    left two copies of each Cypher extension. Pi then fails to start (`Tool "goal_complete" conflicts
    with …`), and so do Pi model listing, memory passes and Pi subagents.
  - Released installs reach the Runtime through `pi-runtime/current`, so this looks dev-only. I fixed it
    by hand twice; the third time the write needed an approval I was told not to wait for, and it broke
    check (3).
- **"With permission control off → exactly one refusal card": two identical cards per refusal.** The
  re-dispatch loop itself is gone.
- **"Settings warning … picker line": not reachable in a new chat.** The tab click picks the runtime.
- **"… gone when on":** true for Settings. The composer line stays until the agy model list reloads.
- **"(4) a grep/list in the project runs without asking" via agy's own tools: the model doesn't have them.**
  `gemini-4-hydrogen` under `agy acp --sandbox` says `list_dir`/`grep_search` are not available, and uses
  `run_command`. R4's rows were verified only by tests.
- **"Earlier rigs' faux provider" for the Pi leg: none was configured.** `SavePiProvider` providers speak the
  Anthropic messages API (`/v1/messages?beta=true`), not chat completions. My first mock answered in the
  wrong format and the turn hung until Stop (`s5-41`).
- **Thought level "low" for every agy turn: one turn ran at High.** Picking Gemini 4 Hydrogen in the
  picker for a chat that was on Pi (`s5-44`) set agy's default level, High, not the last-used Low. I
  noticed it only after the turn.
- **"Keep escalations to single plain sandbox-escape reruns, no owner approval needed": two stalls.**
  - My stage overlay at ~00:33 contained an `rm -rf` of my own scratch copy. It tripped the same stale
    `ios-chat2-heal` ledger rule as packaging. It waited for the (asleep) owner until the orchestrator
    stopped it at ~01:20: ~47 minutes lost.
  - `scripts/package-pi-runtime.sh` hits the same rule (step 2).
- **From the step reports (carried over, still true):**
  - the tier needed no driver change;
  - iOS has no Antigravity settings page;
  - there was no positive re-dispatch test before N3;
  - the engine can't tell a configuration refusal from a transient crash before the first turn;
  - "agy keeps streaming the first prompt's text until its `end_turn`" is wrong (`end_turn` comes at once);
  - out-of-project *reads* don't ask on Pi either (case 105), so R4 decides them as Pi does;
  - packaging never touched another worktree (stale ledger entry);
  - N5 needed no Rust change;
  - the baseline `driver.test.mjs` was green only while the running chat's level happened to be
    workspace-write.

## Still open

- **Two identical error cards per refused start** (Error + `Done.error`). This predates these fixes; the
  Claude harness does the same.
- **The composer warning goes stale after control is turned on**, until the agy model list reloads
  (`crates/ui/src/pickers/loads.rs:400-404` refreshes `agy_control` only on that load).
- **The picker line is never seen in a new chat**: clicking a runtime tab picks it. It is unverified for an
  existing Pi/Claude chat.
- **N1 transient:** while the boundary is pending, the steer bubble is drawn under the half-streamed text,
  then moves (`s5-32`).
- **A hung hook bridge holds the turn until Stop, or until agy's hook timeout (24 h since plugin 1.0.2).**
  The driver's budget only covers a bridge that reached it. Fail-closed holds, since the call never runs.
- **N5:**
  - children get no parent model (the child ran on Pi when the agy model was asked for);
  - the child's answer was not seen live;
  - the background outbox is in memory only;
  - `/orchestrate` and `/subagents` are not wired.
- **R4 tools are not offered to this model** in `agy acp`. Also, `protocol/vectors/tool-kinds-v1.json` has no
  agy rows for them.
- **4a's findings:**
  - `MIN_PLUGIN_VERSION` is still 1.0.1 (`agy-driver/driver.ts:46`), so old-plugin hosts deny an owner
    answer given after ~10 min;
  - the iOS model picker's hidden checkmark is read as "Selected" (`ModelPickerSheet.swift:279-283`);
  - "Edited 1 file · 1 denied" is shown for a turn whose only edit was denied.
- **Step 2's open items:**
  - the packaging staged suites still inherit the caller's `CYPHER_*`/`PI_*` env;
  - the fake agy's tier shape and `driver.test.mjs:588` still use a string;
  - the 24 h hook timeout is not verified live;
  - the packaging approval prompt (stale ledger entry of chat b6000df8 for `ios-chat2-heal`).
- **Step 3's open items:**
  - a start that crashes once and then succeeds on retry no longer re-dispatches steers sent during the
    start: their messages stay, but are not answered;
  - `spawn_startup_retry` drops a dying first run's steers without draining its ledger;
  - iOS `NavigationChromeTests…AnimatedPushAndPop` timed out once in a cold full run and passed alone.
    It **passed** in this round's full run (899/0), so it stays a single unexplained load-timing failure.
- **Not explained, not investigated:**
  - at 00:48 the idle reaper logged `re-dispatching steer orphaned by a dying run` for the fork chat
    `acf6cbf2` (I sent no steer there);
  - `agy-desktop`'s engine and UI were gone when I came back at 01:19, with no crash line (last log line 01:12).
- **Not done live:** usage display, resume after an engine restart, the agy↔Claude hand-off (this round),
  R7's agy-side level, Always / Deny-and-stop, an encrypted chat, push.

## For the owner to decide before a PR

1. **Release train.** The fixes span three deliveries:
   - **Runtime 1.5.2.8:** agy-driver N1/N2/R4/N5 and plugin 1.0.2;
   - **desktop:** engine N3, tier, `permissionControl`, the warning UI;
   - **iOS:** the warning and the vector-kind check.
   No iOS min-version gate exists, so the iOS build should be out before a desktop that relies on it.
   The desktop shows the warning only with an engine that sends `permissionControl`.
2. **Plugin 1.0.2 rollout.**
   - Hosts with 1.0.1 show "Out of date · Reconnect", and the plugin reinstalls only through Settings →
     Agents → Antigravity → Reconnect. It worked here.
   - Decide whether to raise `MIN_PLUGIN_VERSION` to 1.0.2 (forces Reconnect before any agy chat) or accept
     the 600 s limit on old hosts.
3. **Refused-start semantics:** accept that steers queued behind a transient pre-start crash are not
   re-dispatched (N3), or ask for a crash/refusal distinction from the harness.
4. **A watchdog for a hung hook bridge** shorter than agy's 24 h hook timeout, or rely on Stop.
5. **The stale permission-ledger entry** (chat b6000df8 → `ios-chat2-heal`) that makes packaging and any
   `rm -rf` of a runtime-built path ask: remove it, or teach the policy that the operands stay in `OUT_DIR`.

## Leftovers and how to undo them

- **`agy-desktop` is running** for the owner, on `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64`,
  with permission control ON.
  - Stop: `CYPHER_DEV_INSTANCE=agy-desktop scripts/dev-instance.sh stop all`.
  - Pi is broken on it (two extension lists). To fix, keep only the package's entries in
    `~/.cypher-development/local-engine-agy-desktop/pi-runtime/agent/settings.json`: drop every
    `packages`/`extensions` entry containing `scratchpad/stage-head/`, then restart. The pre-change backup is
    `agy-desktop-settings.json.bak` in my scratchpad.
- **Pi provider `mockpi` on `agy-desktop`.**
  - Undo: `target/debug/examples/rpc_probe ~/.cypher-development/local-engine-agy-desktop RemovePiProvider '{"id":"mockpi"}'`.
  - Its mock server (`mockllm.py`, port 27699) was stopped.
- **Owner's agy:**
  - plugin `cypher-antigravity` 1.0.2 is installed (via the app's Reconnect, from my scratch stage).
    Undo: `agy plugin uninstall cypher-antigravity`, or Disconnect in Settings;
  - ~16 agy conversations from these checks. Undo: `agy conversations clean`.
- **Chats in `agy-desktop`:** "File Access Permission Ha…" + its fork, "Directory Listing and Sear…",
  "Pi leg: remember the code…", "Cypher Subagent Model…" and its child. Delete or archive them in the UI.
- **Files on disk:**
  - scratch stage clone (~615 MB) and mock files in my scratchpad;
  - not deleted, because `rm -rf` there trips the ledger rule; they go with the scratchpad.
  - iOS derived data `target/ios-unit-tests-agy4`; undo with `rm -rf target/ios-unit-tests-agy4` (asks the
    owner, same rule).
- **Not touched:**
  - the old worktree/branch `cypher-antigravity` @ `07fe049b` (its `target/agy-desktop-project` was read
    as the project);
  - simulator F6C6C50A (still booted; not deleted);
  - 4a's `agy-phone`;
  - step 2's `scripts/package-pi-runtime.sh` and `pi-runtime/extensions/cypher-permissions.staged.test.mjs`.
    Both are committed in `dce729e8`, and `git status` is clean.
