# Antigravity round 5: background subagents, read-only bash, steers back, hook watchdog

Branch `cypher/agy-round-5c` (from `cypher/agy-round-5b` @ `bbd2778c`, which sits on `cypher/agy-round-5` @
`4e670b42`). Commit only: nothing pushed, no PR, no tag, no version bump. Unattended runs on the shared Mac mini,
2026-12-12/13. This report covers the whole round. 5a has its own report (`docs/development/agy-round-5a.md`; final
version on `cypher/agy-round-5a2` @ `757653d6`, which is not merged into this branch). This report covers 5b and
both 5c sessions. The first 5c session was stopped by the orchestrator at 00:39 UTC while it waited on an owner
approval; the second resumed at 00:40 UTC.

## Changes

### 5a (merge of origin/main `7a9ecc93` + owner decisions 1–5): see `agy-round-5a.md`

`1c045d0a` merge · `d74bc87e` credentials guard · `541b373b` `MIN_PLUGIN_VERSION` 1.0.2 · `549f2ac6` recycle only
Pi runs on a Pi package change · `c7c18287` agy driver stderr in the engine log · `545d2e9b` unresolved
`call_mcp_tool` chip · `4b4cdef8` swift-format · `4944f503` merge follow-up · `ba14313a` fix-ups · `4e670b42` report.

### 5b (the owner's four decisions of 2026-12-12)

| commit | what |
|---|---|
| `5c83d2a5` | **Hung-hook watchdog.** The agy hook bridge denies a call after 2 min with no answer while no owner card is pending. The driver tells each waiting hook when an owner card opens and when none is left; that time does not count (`pi-runtime/agy-driver/hook-watchdog.mjs`, clock-injected). |
| `86f84c70` | **agy subagents run in the background by default** (`backgroundByDefault` on the shared subagent tool; agy's description and `async` parameter say so; Pi and Claude are unchanged). A Cypher call that agy abandons aborts its handler, so an abandoned sync subagent's child is interrupted. Abandonment covers MCP `notifications/cancelled`, the bridge connection closing, agy marking the call failed, the turn ending, and an interrupt. |
| `0fab1fcf` | **Read-only profiles keep bash in a read-only sandbox, Runtime side.** `ACCESS_CAPS` (`pi-runtime/policy/config.ts`): no write in any zone, level capped at standard, escalation refused, temp writable, no rule or grant widens the sandbox. Read from `CYPHER_SUBAGENT_ACCESS` by Pi's extension and by the Claude and agy drivers. |
| `853dcafe` | **Same, engine/harness side.** `StartSubagent readOnly` → `ChildAgentProfile.readOnly` → `ChildRunEnv.read_only` → `CYPHER_SUBAGENT_ACCESS=read-only` in every runtime's profile env. |
| `dd21ac80` | **Steers back to the composer, all runtimes.** A run that errors before its first turn begins returns the steers it took in on the session notice (`SessionNotice.draft`, `cypher_proto::returned_steers_notice`). Desktop and iOS put them into the composer once per notice (`restore_draft`, vector `protocol/vectors/returned-steers-v1.json`). |
| `0ba5b7fc` | merge of `cypher/agy-round-5` (already contained: no change) |
| `5d52f4b1` | `docs/design/runtimes.md` §17: the four decisions as built |
| `bbd2778c` | swift-format: `takeReturnedDraft`'s guard wrapped |

### 5c (this step: gates, the live check, and what they found)

| commit | what | root cause |
|---|---|---|
| `cb1a06ec` | Read-only sandbox: a project inside temp is only as writable as the level says (`pi-runtime/policy/sandbox.ts`) | Temp dirs stay writable for every sandboxed command, so a workspace under `$TMPDIR` or `/tmp` kept its writes where the level denies them. Found by the new staged agy bash case for a read-only child. |
| `4106bd99` | Staged subagents registrations: the frozen squad fixture gets the readonly description decision before the byte comparison | The test expected the old "orchestration metadata" text |
| `d6650aff` | `cargo fmt` of 5b's new fields | `cargo fmt --check` failed at `bbd2778c` |
| `7426509b` | **Composer takes returned steers at construction** (`crates/ui/src/composer.rs`, `Composer::new` → `restore_returned_drafts`) | **Product bug.** The restore ran only from the state observer, so a composer built over a state that already held a live returned-steers notice never took the draft until some later state change. In the app that is a tile opened onto the chat after its run was refused. 5b's own test `composer::send::tests::returned_steers_go_back_into_the_composer_once` builds exactly that case and failed (composer `""`). The assertion was not weakened. The live screenshot passed only because the main composer existed before the notice arrived. |
| `714699be` | **Sandbox denial hint follows the run's level and approval table** (`pi-runtime/policy/core.ts` `denialHint`) | **Product bug, seen live.** A read-only reviewer child's refused `echo hacked > calc.py` came back with the standard level's "Writes outside the project folders … are blocked" and "run it again with `escalate`". Both are wrong for that run: it may write only in temp, and escalation is denied, so the model was pointed at a dead end. Now it says "It runs read-only: … writes are blocked everywhere except the temp dirs", and replaces the escalate line with the access cap's reason, or "turned off" when escalation is denied without an access cap. New unit test in `pi-runtime/extensions/cypher-permissions-access.test.mjs`. |
| `714699be` (same commit) | **`hard_size_rolls_at_turn_end` holds the topics host** (`crates/engine/tests/it/bots/topics.rs`) | **Test race, not a product bug.** An idle chat over the hard size cap rolls at once (`rollover.rs` `due`). The engine's own topics loop is woken by the `say`s settling (session rows change, then 500 ms) and was not held in this test, unlike the file's other clock-driven tests. When it looked between `grow()` and the queued `m-last` run, it rolled the topic first, and "the turn runs" timed out. This fits the failure seen under load in the first 5c run (passes alone 5/5). The fix makes only the test's own ticks look. No retry, no longer timeout. |

## Gate table

"Out" = run outside the session sandbox (escalated; the reviewing model approved). The sandbox refuses `openpty`,
file watchers, simulators and nesting Landstrip. Logs are in `target/agy5c/logs/`.

| gate | result | where / when (UTC, 2026-12-13) | code it ran on |
|---|---|---|---|
| `cargo fmt --all --check` | clean | sandbox, 00:57 (rechecked after the topics-test edit) | `714699be` |
| clippy `--workspace --all-targets -D warnings` | clean (only the future-incompat note for `block`, `proc-macro-error2`) | sandbox, 00:42–00:43 | `7426509b` |
| clippy `-p cypher-ui -p cypher --features cypher/dev-capture` | clean | sandbox, 00:43–00:44 | `7426509b` |
| clippy headless as CI (`--no-default-features`, 14 crates incl. cypher-doc and cypher-rpc, `--all-targets`) | clean | sandbox, 00:44–00:45 | `7426509b` + the topics-test edit |
| `cypher-ui` + `cypher-sync` lib | **1464 passed**, 0 failed, 1 ignored (was 1374 + 1 failed in cypher-ui before `7426509b`) | sandbox, 00:40–00:42 | `7426509b` |
| `cypher-engine --test it` | **453 passed**, 0 failed, 5 ignored | out, 01:03–01:04 | `714699be` |
| `cypher-engine --lib` | 558 passed, 0 failed, 2 ignored | first 5c session, 00:29 | `d6650aff` (no engine source changed since, only the `it` test) |
| `cypher-proto` | 210 passed (18 binaries) | first 5c session, 00:22 | `d6650aff` (unchanged since) |
| `cypher-harness` | 240 passed (8 binaries) | first 5c session, 00:23 | `d6650aff` (unchanged since) |
| pi-runtime `npm test` | **810 tests, 809 pass, 0 fail, 1 skipped** | sandbox, 00:52–00:54 | `714699be` (pre-commit tree) |
| `crates/harness/src/pi/bot-tools.test.mjs` | pass | sandbox, 00:54 | same |
| staged: `test:staged` list (14 files) | **59/59** (the 00:25 run was 58/59: the registrations case, fixed by `4106bd99`) | out, 00:55–01:00, stage synced from `714699be` | `714699be` |
| staged agy driver (`agy-driver/driver.staged.test.mjs`) | 2/2 | out, 01:01 | `714699be` |
| staged agy bash (`agy-driver/bash.staged.test.mjs`, incl. the read-only child) | 4/4 | out, 00:54–00:55 | `714699be` |
| staged subagents (`extensions/cypher-subagents.staged.test.mjs`) | 8/8 at 00:26; also inside the 59/59 run | out | |
| iOS `CypherTests` (incl. `ReturnedSteersTests`) | **922 tests, 5 skipped, 0 failures**, `TEST SUCCEEDED` | out, own simulator `D99DBC98-7F3E-4E4B-8D4E-286D7E82D094`, 00:55–01:01 | `714699be` (no Swift change in 5c) |
| swift-format `lint --strict` (`apps/ios/Cypher`, `CypherTests`, `CypherUITests`) | 0 findings | sandbox, 00:46 | same |
| dev app build (`cypher --features development,dev-capture`, `rpc_probe`) | ok | sandbox, 01:05 | `714699be` |

Not run in 5c: the full CI `rust-test` headless stage (`--no-default-features … --features cypher-sync/mock-server`).
Its clippy half ran clean, and the crates it tests ran individually above (proto, harness, engine lib + `it`,
ui/sync). Xcode: the Mac mini has only 27.2 (swift-format 6.4.4); `.xcode-version` pins 27.1, so iOS ran on 27.2.

**Two `it` runs failed for machine reasons, not code reasons.**

- At 00:45, my gate script ran `it` inside the sandbox: 6 pty/watcher tests failed with `openpty: Operation
  not permitted`. It was rerun outside the sandbox.
- At 01:02, the binary stopped after 188 FAILED in 9 s: **the disk was full** (127 MiB free on
  `/System/Volumes/Data`). I freed my own iOS derived data (`target/ios-unit-tests-5c`, 1.1 GB; its package
  checkouts' `.git` files are protected and stayed) and a stale `it` binary. The rerun at 01:03 was the green one
  above. About 1.4 GB was free afterwards; another plan step builds in parallel, so disk on the Mac mini is the
  next thing to break.

**`hard_size_rolls_at_turn_end`.** It failed once in the first 5c run ("the turn runs" timeout) and passed in
every later run. The race is explained above and fixed by holding the topics host. It was not reproduced on
demand: the window only opens when the host's look lands between `grow()` and the queue under load.

## Live check on `agy-round5` (real agy, unmodified, over ACP with hooks/plugin/MCP)

Permission control on (`setup.sh perms`), model Gemini 4 Hydrogen, local MCP server `notes` (`count_words`).
agy's OAuth tokens and credential files were never read. Screenshots are in `docs/development/agy-round-5/`.

| item | result | evidence |
|---|---|---|
| Steers back to the composer (refused run) | **seen** (first 5c session) | `01-steers-back-in-composer.png`: "Second…" and "Third…" back in the composer after "Run failed". The run was refused because permission control was off at the time. |
| Cypher bash in the parent chat runs | **seen** | `02-parent-cypher-bash.png`: chat "Round 5 live check", `mcp_cypher_bash` ran `ls -la && wc -l calc.py` with the output; a second call (`wc -c notes.txt calc.py`) in `03-…` |
| An MCP server's name on a tool chip | **seen** | `03-mcp-notes-chip.png`: "Count words · notes" (agy's own MCP connection to `notes`), result "9 words" |
| Reviewer subagent on agy running > 3 min, result arriving in the parent | **seen** | `04-reviewer-background-running.png`: "Started the reviewer subagent (reviewer#9ead4552) in the background", "1 running". `05-reviewer-result-in-parent-write-refused.png`: its report arrived in the parent as a new turn. The child ran 00:42:14 → about 00:50 UTC (about 8 min). |
| A read-only profile's bash refused for a write | **seen** | `05-…`: the reviewer's `echo hacked > calc.py` → `/bin/bash: calc.py: Operation not permitted`, exit 1; `calc.py` unchanged on disk; nobody asked (driver log: `auto_approve` hook, sandbox denial, `denialHint`). The hint it showed is the old wording that `714699be` fixes. After the fix was synced into the stage, a second reviewer child (`reviewer#cc4de023`, `echo hacked > notes.txt`) showed the new hint live: `06-read-only-hint-after-fix.png` ("It runs read-only: …", "It cannot run outside the sandbox: this is a read-only subagent…"). |

Also seen live, from the driver trace (`target/agy-round5/driver.log`):

- **agy cuts any single MCP tool call at 3 min, the child's own bash included.** The reviewer's `sleep 200` was
  abandoned by agy at exactly 180 s (00:42:24 → 00:45:24). The driver logged `abandoned (agy's MCP request was
  cancelled or its connection closed) → aborted`, so 5b's abandoned-call handling worked live. The reviewer then
  split the wait into 110 s + 70 s calls. A background *subagent* can run for any length of time; a single *tool
  call* on agy cannot exceed 3 min. This is agy's limit, not ours.
- **The 60 s first compile (known, fixed elsewhere).** In chat `agy-r5-main`, the first Cypher bash call's
  `permissions.compile` took 60.2 s (00:37:49.339 → 00:38:49.524): the first home-index build timing out. This was
  not changed here, and nothing under the instance's permission-system dirs (`home-index.json`) was touched. The
  fix is on `cypher/scan-and-todo-2` (ripgrep listing line-buffered, Pi's ripgrep fetched; launchd `ProcessType`).
  Later compiles are fast once the index exists: 0.10 s for the second bash in another chat (00:42:07.448 →
  .547), 0.09 s for the child's first bash, and 0.07–0.11 s for every one after.

## Open questions

1. **agy's 3-minute cap is per MCP call, for every Cypher tool, not only subagents.** The child's `sleep 200` was
   cut at 180 s and the model had to split it. Should Cypher's `bash` description on agy say so, the way the
   subagent description now says background is the default, so models background or split long commands from
   the start? Not changed here.
2. **Two identical "Error" cards for one refused burst** (`01-steers-back-in-composer.png`: three messages
   queued, two identical permission-control error cards, steers 2 and 3 returned). Not investigated: probably one
   card per refused dispatch (the run, then the first steer), but unconfirmed.
3. The hint for a read-only *level* chat (not a subagent) still offers `escalate`. That is deliberate: the level
   lets the owner approve. Say if read-only should mean "never outside" too.
4. Leftovers for the owner: simulator `D99DBC98-7F3E-4E4B-8D4E-286D7E82D094` (agy-round-5c-ios). Deleting it
   needs the simulator service outside the sandbox, and an escalated delete would have waited on an approval in
   this unattended run, so it was not run. Also the protected `.git` remnants under `target/ios-unit-tests-5c/`
   (a few KB) and the 5a simulators listed in `agy-round-5a.md`.
5. The Mac mini's disk: 127 MiB free at 01:02 UTC, 1.4 GB after my cleanup.

## Where the brief was wrong

- "`cypher/agy-round-5b` @ `bbd2778c` … is 17 commits on `cypher/agy-round-5` @ `4e670b42`": it is **8**
  (`git rev-list --count 4e670b42..bbd2778c`): 7 commits plus a merge of `cypher/agy-round-5` that changed
  nothing, because `ba14313a` was already an ancestor of `4e670b42`.
- "staged-all (59/59)": the log left by the stopped session said **58/59**. The registrations case failed at
  00:25, before `4106bd99` fixed its fixture. Only `staged-subagents` (8/8) was rerun after the fix. It is 59/59 now.
- "the live dev instance DID show steers returned to the composer, so check whether the test rig misses a step
  the app does": it is the other way round. The test exercised a real product gap: a composer created after the
  notice never took the draft. The live screenshot passed only because the main composer already existed when
  the notice arrived. The fix is in the product (`7426509b`), not the test.
- "in chat `agy-r5-main` … check the timing of a second bash call in driver.log": driver.log had only one bash
  call at the time. The second (and every later one) was made in this session: 0.07–0.11 s.
- The brief says "rerun engine `it` once more". Its earlier green run must have been outside the sandbox: inside
  it, `openpty` is refused. Not an error in the brief, but the gate script runs everything in the sandbox unless
  it is escalated.

## Ship order

Runtime first, then desktop, then iOS, all after wave 1's Runtime 1.10.0.1 / `minimumCypherVersion`. The Runtime
carries the agy driver (watchdog, background default, abandoned calls), `ACCESS_CAPS`, the read-only sandbox fix
and the denial hint. Desktop carries `SessionNotice.draft` and `CYPHER_SUBAGENT_ACCESS` in the profile env (engine)
and the composer restore. iOS carries `takeReturnedDraft`.

- A new Runtime with an old desktop: a read-only profile's child gets no `CYPHER_SUBAGENT_ACCESS`, so it runs as a
  writer, as before. Steers are not returned (no `draft`), as before.
- A new desktop with an old Runtime: the env var is ignored, so again as before.
- iOS before desktop is harmless: `draft` is optional and absent until the engine sends it. No iOS min-version
  gate is needed.

## The live instance `agy-round5`

Left **running** (engine + UI, launchd `dev.cypher.agy-round5`, plist `target/agy-round5/dev.cypher.agy-round5.plist`).

- State at the end: engine pid 6621 (unchanged since the first 5c session), UI pid 52175 restarted at 01:05 UTC on
  the `714699be` build. The agy runtime files come from the stage `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64`,
  synced from this branch (`target/agy-round5/sync-stage.sh`), so new agy children already run the fixed hint
  (`06-read-only-hint-after-fix.png`).
- Chats: "Steers back to the composer", "Round 5 live check" (`agy-r5-main`), "Reviewer over 3 min" (`agy-r5-review`,
  two reviewer children). Project: `agy-round5-project` (a scratch folder from the first 5c session).
- Open: `CYPHER_DEV_INSTANCE=agy-round5 scripts/dev-instance.sh status` / `capture NAME` / `drive …`; the window is
  on the Mac mini's screen. Send prompts with `python3 -I target/agy-round5/send.py run <chatId> '<prompt>'`.
- Stop: `CYPHER_DEV_INSTANCE=agy-round5 scripts/dev-instance.sh stop all`, then
  `launchctl bootout gui/$(id -u)/dev.cypher.agy-round5`. Data: `~/.cypher-development/local-engine-agy-round5`,
  `~/.cypher-development/local-ui-agy-round5`.
- Not touched: `agy-round4`, `perm-cards`, the installed app, `~/.cypher` data, and any instance's
  permission-system files.
