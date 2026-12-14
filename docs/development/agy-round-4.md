# agy round 4 — merge of agy-fixes-3 + tool-catalogue, gates, fresh dev app, live smoke

Date: 2026-12-11. Branch `cypher/agy-round-4` (worktree `cypher-agy-round-4`, from `cypher/agy-tool-split` @ `b925c649`).
Commit only: nothing pushed, no PR, no tag. Unattended last step of the plan.

## Commits

| sha | subject |
|---|---|
| `fb6f8f92` | Merge cypher/agy-fixes-3 into agy-round-4 (head `321bfb71`) |
| `45a3f751` | Merge cypher/tool-catalogue into agy-round-4 (head `814d4d93`) |
| `f28e5116` | call_mcp_tool shows as the MCP call it makes (driver + Rust twin, one resolver with the policy); catalogue row for an unresolved one; tool-kinds about text |
| `2834a8cf` | rustfmt agy_mcp_call |
| `00b52a8a` | staged test for Cypher's bash over MCP (chat and child, owner's permission settings); live smoke screenshots |
| `0f0196e7` | agy driver: a prompt's reply is handled in stream order (root cause of the N1 steering flake) |
| `da9bae15` | the staged bash test also runs with the engine's chat env (level file, owner words, chat id) |
| (this file) | report |

## 1. Merge

Both merges were clean: no textual conflicts, because the branches touch disjoint files. Semantic overlaps and how I resolved them:

### `call_mcp_tool` (step 1's decided tool vs. step 2's catalogue)

I did more than add a catalogue row. Before writing a row I checked the doc layer: `crates/doc/src/parts.rs`
`sanitize_tool_call` drops every `unknown` call's input except `KEPT_INPUT`, so a catalogue row whose label or detail
comes from `ToolName`/`ServerName` would have shown a bare fixed label in every synced transcript. The privacy
decision on widening `KEPT_INPUT` is still the owner's. So I took the catalogue's **existing MCP mechanism** instead:
agy's lazy call is now **decoded as the call it makes**, the same `ToolCall` as its eager `mcp_<server>_<tool>` form.
The chip then shows "Create issue · github" with the MCP icon, from the `mcp` kind row. The doc already keeps
`server` and `tool` for every `Mcp` call, so nothing new is kept.

- One resolver for policy and transcript: `pi-runtime/agy-driver/tool-kinds.ts` `AGY_MCP_CALLS` + `agyMcpCall`
  (server `cypher` or one this chat passed, both names readable, `Arguments` an object or a JSON string of one).
  `policy-host.ts` `resolveCall` now uses it (its own copy of that logic is gone), and its table row spreads the
  same field lists.
- Transcript (`agyToolCall`): Cypher's server → the Pi twin (`call_mcp_tool {ServerName: cypher, ToolName: bash,
  Arguments: "{\"command\":…}"}` → `exec`); an owner server → `{kind: mcp, server, tool, input: Arguments}`.
- Rust twin, `crates/harness/src/agy/wire.rs` `AGY_MCP_CALLS` + `agy_mcp_call`, gives the same results; checked by the
  shared `tool-kinds-v1.json` agy rows (`tool_kinds_vectors`).
- A call that cannot be resolved (a server the chat did not pass, unreadable names) stays `unknown call_mcp_tool`.
  It now has a catalogue row in `protocol/vectors/tool-display-v1.json`: label **"MCP tool"**, icon `mcp`, detail
  `ServerName`, group `other`, runtime agy. The iOS copy was regenerated with `scripts/gen-tool-catalogue-swift.sh`.
  **The doc drops that `ServerName`** (not in `KEPT_INPUT`), so in a synced transcript this fallback shows "MCP tool"
  without a server. I did not widen privacy for it; it is the owner's open decision.
- Vectors: three `call_mcp_tool` cases in `agy-acp-v1.json` `toolKinds` (owner server, Cypher server with string
  Arguments, a server not passed) and the same three in `tool-kinds-v1.json`, two of them with `chip` (checked by
  cypher-ui `tool_kinds_chip_vectors*` and iOS `ToolKindsChipTests`). `docs/development/tool-catalogue.md` gained the row.

### `tool-kinds-v1.json` description

The stale sentence "(an `unknown` one the generic tool chip with its name)" now says the call is named by its
tool-display-v1.json row or by the humanised fallback, never by the raw name. A second stale reference in the same
text was also wrong: the chip code is iOS `ToolChipContent.swift`, not `BotToolChips.swift`; fixed too. I added one
sentence on how `call_mcp_tool` decodes.

### Raw-underscore check of step 1's new names

- `commands.ts`: every user-visible string uses command names with hyphens (`/agy-customizations`,
  `/run-workflow`…) and none has `_`.
- Prompt lines (`toolSplitNote`, `commandsNote`) and deny reasons (the profile denial listing `read_file …
  mcp_cypher_bash`, the schedule pointer naming `mcp_cypher_save_routine`) are text **for the model**. The user sees
  them only inside a failed call's output body, never as a chip label; I left them as they are, since the model has
  to call those exact names.
- Every tool name step 1 made a decision on resolves to a catalogue row or to the fallback: `call_mcp_tool`, now a row
  or decoded as above; `invoke_subagent`/`subagent` → "Subagent"; `list_resources`/`read_resource` → rows.
- Seen live: chips "Subagent · reviewer", "Run ls -la …", "Thought", the summaries "Ran 1 subagent · 1 failed" and
  "Ran 1 command · 1 thought". No underscores anywhere on screen.

## 2. Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | clean (after `2834a8cf`; it first failed on my own new `agy_mcp_call` signature) |
| `cargo clippy -p cypher-harness -p cypher-engine -p cypher-proto -p cypher-ui -p cypher-doc --all-targets -- -D warnings` | clean |
| `cargo test -p cypher-proto` | 195 passed, 0 failed |
| `cargo test -p cypher-doc` | 157 passed, 0 failed |
| `cargo test -p cypher-harness` (lib + all tests) | lib 121/0 (incl. the new tool-kinds rows), agy 15/0, claude 20/0, mock 6/0, pi 74/0, shell_env 1/0; **agy_never_names_credentials 1 FAILED, pre-existing** (below) |
| `cargo test -p cypher-ui --lib` | 1370 passed, 0 failed, 1 ignored |
| `cargo test -p cypher-engine --lib` | 544 passed, 0 failed, 2 ignored |
| `cargo test -p cypher-engine --test it` | 441 passed, 6 failed, 5 ignored in the sandbox. The 6 are the pty/terminal tests (`repos::repos_diffs_terminals::*` ×5, `sync::device_routing::terminal_stream_proxies_over_the_relay`); rerun outside the sandbox, both modules: **33/33 pass**. So `it` is 447/0 |
| agy driver suites (`agy-tools`, `driver`, `mapper`, `profiles`; `node --test --test-timeout=60000`, scrubbed env) | 122/122 (121 before the new acp-client test) |
| pi-runtime `npm test` (scrubbed env) | first run 763 pass / **1 fail** / 1 skip: the N1 steering test, root-caused and fixed (below); after the fix **765 pass / 0 fail / 1 skip** (766 tests) |
| staged: `driver.staged.test.mjs` + `tools/policy-calls.staged.test.mjs` on my stage | 6/6; agy adapter 201/204 rows match (3 have no agy tool), fake SDK 204/204. Rerun after the driver fix: 6/6 |
| staged: new `agy-driver/bash.staged.test.mjs` (outside the sandbox: Cypher's bash nests a seatbelt) | 3/3 (chat, child, engine env) |
| iOS full `CypherTests` once, own simulator, `DEVELOPER_DIR=/Applications/Xcode.app/…` | **906 run, 4 skipped, 0 failures** (`** TEST SUCCEEDED **`), incl. `ToolCatalogueTests` 6/6 and `ToolKindsChipTests` 3/3 |

**Pre-existing, confirmed, guard not loosened:** `crates/harness/tests/agy_never_names_credentials.rs` fails on
`pi-runtime/agy-driver/driver.ts:111,120` and `driver.test.mjs:953` (`~/.gemini/antigravity-cli/brain`, the artifact
folder). The same lines are at the base: `git show b925c649:pi-runtime/agy-driver/driver.ts` has them at 110/117,
and `driver.test.mjs` at 949. Owner decision (agy-fixes-3 §Open 1): allow exactly the artifact folder, or find
the folder another way.

**Flake fixed at the root (N1 steering).** In the first full `npm test`, `driver.test.mjs` "steering (N1)" got
`[…, "Squid: 3.", "steered", …]` where it expected `steered` before the second answer's text. This is the same agy-suite
failure agy-fixes-3 saw once without a capture. Root cause, in `pi-runtime/agy-driver/acp-client.ts`: `dispatch`
handles every line of a stdout read synchronously; a notification runs its handler at once, but a response only
resolves a promise, so the driver's `mapper.reply` ran after **every** line of that read. When agy's end_turn for the
steered prompt and the next model call's first text arrive in one read (writes coalesce under load), the mapper sees
the text first. The `steered` line then falls after the text, and that text is attributed to the previous assistant
message. This is a product race, not a test artefact: live agy writes the same two lines.

Proof, `target/agy-round4/old-order.mjs`: through the old `.then` path, one read `"reply\nupdate\n"` gives
`session/update, reply end_turn`, and two reads give the right order.

Fix: `AcpClient.request(…, inOrder)` calls an in-order handler synchronously where the response stands in the stream
(also on agy's exit), before the promise settles; the driver applies `session/prompt` replies through it. Regression
test: `driver.test.mjs` "acp client: a reply and the update behind it in one read are handled in stream order"
(three chunkings + exit). After the fix: 14 loaded runs of the N1 + new test pass (6 in parallel, 8 serial), and the
full `npm test` passes.

**iOS `NavigationChromeTests…AnimatedPushAndPop`:** passed in my one full run (5.8 s). Since it did not fail, I spent no
time on its root cause. It is still not proven fixed: step 2 saw it time out on 2 of 3 runs.

## Stage

`target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` in this worktree, a `cp -c -R` of
`cypher-agy-fixes-3/target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` (no `package-pi-runtime.sh`, no `rm -rf`).

- After the clone I compared every stage file under `agents`, `agy-driver`, `agy-plugin`, `claude-driver`,
  `extensions`, `features`, `policy`, `tools`, `skills`, `defaults` with this worktree's `pi-runtime/` (`cmp`). The
  only differences were my own edits, which I copied in: `agy-driver/tool-kinds.ts` and `agy-driver/policy-host.ts`
  (for `f28e5116`), then `agy-driver/acp-client.ts` and `agy-driver/driver.ts` (for `0f0196e7`). A final `cmp` pass at
  `0f0196e7`: all overlapping files are byte-identical to HEAD.
- Stage-only files with no repo twin (generated by the packager, left as they were):
  `extensions/cypher-permissions/level.ts`, `defaults/settings.json`.
- `pi-runtime/package.json` changed since `b925c649` (step 1 added `profiles.test.mjs` to `npm test`); it is not part of
  the stage. Tests are not staged.
- The new `bash.staged.test.mjs` is not in `package.json`'s `test:staged` (neither is `driver.staged.test.mjs`).

## 3. Dev instance for the owner

- **Name `agy-round4`**. One-shot launchd job **`dev.cypher.agy-round4`**, plist
  `/Users/administrator/.cypher/worktrees/cypher/cypher-agy-round-4/target/agy-round4/dev.cypher.agy-round4.plist`
  (RunAtLoad, KeepAlive false, AbandonProcessGroup, clean env with PATH incl. `/opt/homebrew/opt/rustup/bin` and
  `/opt/homebrew/bin`, `RUSTUP_HOME`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0` so the script's build is a
  no-op, `CYPHER_HARNESS=pi`, `CYPHER_PI_RUNTIME_DIR` = the stage above). launchd output: `target/agy-round4/launchd.{out,err}`.
  Data: `~/.cypher-development/local-engine-agy-round4`, `~/.cypher-development/local-ui-agy-round4`.
- Binary `target/debug/cypher` (`development,dev-capture`), built from `f28e5116`'s Rust. The Rust changes after it
  are formatting only. `rpc_probe` built too.
- Configured via `rpc_probe` (`target/agy-round4/setup.sh`): permission control **ON** (every approval `ask`, no judge
  model), Antigravity enabled. Status: agy 1.5.25, plugin `connected`, installed 1.0.2 = wanted 1.0.2 (not reinstalled
  or touched), signed in, `permissionControl: on`. The project `agy-round4-project` is in this session's scratchpad
  (`/private/tmp/claude-501/…/scratchpad/agy-round4-project`, outside every repo; `calc.py`, `notes.txt`).
- **Pi provider:** no mock and no new provider. `ListPiProviders`: **Claude (claude-cli) `connected`** (the owner's
  Claude CLI, as on agy-split), ChatGPT and Devin `signed_out`. I signed in to nothing.
- The new window was up and seen (`01-window.png`). After that, the owner's old instance was stopped:
  `CYPHER_DEV_INSTANCE=agy-split scripts/dev-instance.sh stop all` (from the tool-split worktree: ui and engine
  exited), then `launchctl bootout gui/501/dev.cypher.agy-split`. Its data is kept. Only the new window is open.
- **The instance is left running.** To stop it, from this worktree:
  `CYPHER_DEV_INSTANCE=agy-round4 scripts/dev-instance.sh stop all`, then
  `launchctl bootout gui/501/dev.cypher.agy-round4`.

## Live smoke (one agy chat, `gemini-4-hydrogen`, low; 4 prompts, all via `QueueCommand`)

Screenshots in `docs/development/agy-round-4/`.

| Item | Status | Shot |
|---|---|---|
| Window on screen, fresh instance | **seen** | `01-window.png` |
| (a) read-only subagent: the model called Cypher's subagent tool with `agent: reviewer` | **seen** ("Subagent · reviewer" chip) | `02-subagent-running.png` |
| (a) the child runs **on agy**, not Pi | **seen**: the child tab has the agy mark and reads "Gemini 4 Hydrogen · X-High" (the reviewer's `xhigh`); process tree: engine → second/third `agy-driver/main.mjs` → `antigravity acp`; no Pi process | `04-child-on-agy-stuck-on-bash.png` |
| (a) the child's answer comes back | **NOT seen**. Two separate failures, below | `03-sync-subagent-mcp-timeout.png`, `06-…`, `07-…` |
| (b) "remind me tomorrow at 9am" → routines | **seen**: no tool call; "I can't set up timed or recurring reminders in this chat—please create a routine for tomorrow at 9:00 AM in your Cypher workspace instead." No `/schedule`, no goal tools | `05-reminder-points-to-routines.png` |
| (c) tool chips have proper names/icons, no underscores | **seen** for Subagent (bot icon) and Run (command icon), plus Thought and the summaries. **Not seen live**: a `call_mcp_tool` chip (agy 1.5.25 never uses it with eager servers), any owner-MCP chip | `02`, `04`, `07` |
| Permission cards | none appeared, so none was answered | — |

### Why the subagent's answer did not come back (found live, not fixed)

**1. agy cuts every MCP tool call at 3 minutes.** The synchronous `mcp_cypher_subagent` call failed with
`MCP tool call to server "cypher" timed out after 3m0s: context deadline exceeded` (shot 03). The message is agy's own
(the binary has `callToolTimeout` / `withToolCallTimeout` / `formatCallToolTimeoutError`). The child **kept running**
after its parent's call failed: the pill read "1 running", then "2 running". So on agy a synchronous subagent can
never take more than 3 minutes, and the abandoned child is not cancelled.

- The reviewer profile runs at xhigh, which makes 3 minutes easy to exceed.
- Prompt 2 asked for `async: true`. That call returned at once ("Started … `reviewer#5bac6f8a` in the background"),
  so background subagents do avoid the deadline.
- Recommendation (owner decision, not done): on agy, run subagents in the background by default, or have the agy
  subagent tool return before agy's deadline with the run id and deliver the result later. Also cancel a sync child
  whose parent call was abandoned.
- I did not look for an agy setting that lengthens the timeout. The compliance rule allows only official extension
  points, and ACP's `McpServer` has no timeout field.

**2. Cypher's bash over MCP hangs on this instance, in the parent chat too.** Both children stopped at their first
`Run ls -la && git status -s 2>/dev/null || true` (shots 04, 06) and stayed there for 15+ minutes. Prompt 4 asked the
**parent** chat to run the same command: it hangs the same way (shot 07). So the hang is not specific to children.
What I established:

- For each child, an agy hook process (`agy-plugin/scripts/gate.sh` → `agy-driver/hook-bridge.mjs`) stays alive,
  connected to **that child's own** driver socket (`CYPHER_AGY_SOCKET` checked with `ps -E`), with the 24 h hook budget.
  For the parent's call, no hook process remains (its hook was answered).
- No `bash`/`ls`/`git`/`sandbox-exec` process exists under any driver. The call is blocked inside the driver before
  anything is spawned.
- No permission card is shown, and the chat's `WatchAgentEvents` carries no pending question.
- **The same driver code, the same `permissions.json` (copied from this instance), with the fake agy:
  `bash.staged.test.mjs` passes for a chat, a child (`tools` list) and the engine's chat env (level file
  `workspace-write`, owner words, chat id).** The hang therefore needs something the staged rig lacks: real agy's
  MCP client, or the live engine connection (`CYPHER_ENGINE_CLIENT_MODULE`/`SOCKET`, bot and memory tool modules).
- No root cause. The engine keeps a driver's stderr only as a tail (`crates/harness/src/agy/probe.rs`), so the
  driver's `policy: hook … → …` lines are not readable while it runs. Next step I recommend: log driver stderr lines
  to the engine log at debug level, or keep them in a per-chat file. Then one more live prompt shows where the call
  stops.
- Note for comparison: the agy-split desktop check saw Cypher's bash only on the **escalate** path (a card), never a
  sandboxed run. The driver-level live run that did run `npm test` had no engine.

**State left in the instance:** the smoke chat still has the stuck prompt-4 turn, and both reviewer children are
still "running", waiting on hooks with a 24 h budget. I left them as evidence. The owner can stop them with the
composer's Stop button in the chat and in each child tab, or by stopping the instance.

## What was not verified

- A subagent answer returning to an agy parent (both failures above).
- Cypher's bash running from a live agy chat; the engine no longer re-dispatching after a recycle (step 1:
  driver test only).
- A workspace chat's schedule pointer naming `mcp_cypher_save_routine`.
- A `call_mcp_tool` call live, and the "MCP tool" fallback chip on screen (vector-tested on both clients only).
- The iOS app against this instance (only unit tests).
- The desktop binary is not rebuilt after `2834a8cf`; that change is formatting only.

## Wrong in the brief

- "the owner's free agy account": `GetAntigravityStatus` reports `tier: "Google AI Ultra"` for the signed-in account.
- "(a) … the child must run on agy (not Pi) and its answer must come back": the first half holds; the second does not
  on this build (above), and not for one reason but two independent ones.
- "Step 2 noted one sentence … is out of date": two references in that text were stale (the generic-chip sentence
  and `BotToolChips.swift` as the chip code).
- "Add a catalogue row so it renders like an MCP call (tool name · server)": a catalogue row alone **cannot** show
  tool · server in synced transcripts, because the doc drops an `unknown` call's input. Rendering it like an MCP call
  takes decoding it as one, which is what I did; the row is the fallback.
- "agy_never_names_credentials already fails at base": confirmed.
- "NavigationChromeTests … timed out on step 2's branch": it passed for me once. No change made; not proven fixed.

## Leftovers

- Simulator **`agy-round4-ios` `2A732BDF-D04C-42E2-BBEA-07E38B912685`** (iPhone 17, iOS 27.2), Shutdown, not deleted.
- Dev instance `agy-round4` running (above). Old `agy-split` stopped and booted out, data kept.
- In `target/`: the stage, `target/agy-round4/` (plist, `setup.sh`, `send.py`, `rust-gates.sh`, `ios-tests.sh`, gate
  logs, `ios-full.xcresult`, `old-order.mjs`), `target/ios-unit-tests` (derived data). `pi-runtime/node_modules` was
  installed here with `npm ci`.
- The scratch project is in this session's scratchpad under `/private/tmp`; a reboot may clear it.

## Open for the owner

1. The compliance guard vs. the artifact folder (pre-existing failing test).
2. Subagents on agy: background by default, or return before agy's 3-minute MCP deadline; cancel abandoned sync children.
3. Driver stderr: make it readable while a chat runs, so the bash-over-MCP hang can be pinned with one live prompt.
4. Whether the doc should keep `ServerName` for an unresolved `call_mcp_tool` (privacy; the chip shows "MCP tool" without it).
5. From agy-fixes-3, still open: read-only profiles keep bash; Pi children with a lower thinking level;
   `recycle_idle_sessions` ending Claude/agy runs.

## Addendum (17:05 UTC) — the bash-over-MCP hang: root cause, not a regression, fixed

### Answer to the regression question

The hang was **not caused by this plan's changes**. It was already there at `b925c649`, from the moment the tool
split routed agy's shell through Cypher's bash (`4ebb0812`). The faulty code is the permission library's
sensitive-file walk, `pi-runtime/policy/discover.ts` `walkMatching`: synchronous, and with no time limit.
- `git diff b925c649 ac73f7a9~1 -- pi-runtime/policy` is empty.
- `discover.ts`' last change before the fix is `d80c1085` (2026-11-26, a pure move), an ancestor of `b925c649`.
- The synchronous walk dates back to `fe702ff34` (2026-10-11).
- None of agy-fixes-3's tool-list enforcement / `run_tools`, the parked-send Steered line, the `call_mcp_tool`
  resolver or my in-order reply handler is on the path. The trace below shows the call passes all of them and stops
  inside the library.

### Cause (seen, with evidence)

1. **Driver stderr made readable.** `CYPHER_AGY_DRIVER_LOG=<file>`, default off (`be460cb7`), appends the driver's
   stderr to a file; when set, the driver also traces each Cypher tool call's steps (permission-object calls, the
   request host, bash operations). I set it only in `agy-round4`'s plist (`target/agy-round4/driver.log`) and
   restarted that instance, keeping its data.
2. **Live trace, new agy chat `agy-r4-bash`, one `ls -la` prompt:** hook `mcp_cypher_bash → auto_approve` →
   `tools/call bash` matched → `permissions.syncLevel` ✓ → `checkCommand` ✓ → `gateLine` ✓ → `proxyPort` ✓ →
   `permissions.compile →` and nothing after it.
3. **`sample` of the driver:** all 1556 samples of the **main thread** were in `fs.readdirSync` → `uv_fs_scandir`
   → `__opendir2`, at 0 % CPU. The event loop was frozen. That also explains the children's hook bridges never being
   answered: each child's driver was frozen the same way.
4. **Why it walks:** `Permissions.compile` → `concretePaths` waits, on the first run ever for an agent dir, for the
   home-folder index of sensitive files. No ripgrep was found, so `listMatching` fell back to `walkMatching`.
   - Ripgrep is not on the driver's PATH, and nothing is in the agent dir's `bin/`: Pi downloads its managed `rg` there
     only when a Pi chat runs, and this agent dir has never run one.
   - The fallback walks the whole home folder with `readdirSync`, ignoring the `timeoutMs` the ripgrep path honours,
     and goes into `~/Library` (only `Library/Caches` is skipped).
5. **What blocks:** the TCC log (`tccd`) shows the walk's privacy requests at 16:54:57, all attributed to this
   worktree's new `target/debug/cypher` binary (TCC identity `cypher-b2225795a46f1ff0`, a new identity with no
   recorded decisions): `SystemPolicyAllFiles`, `MediaLibrary`, `AddressBook`, `Reminders`, `Calendar`. One
   `opendir` never returned.
   - Inferred, not proven: a consent decision the background launchd job can never get. I did not look at the Mac
     mini's screen for a dialog.
   - `agy-split`'s older binary finished the same walk once (its `home-index.json` was written at 14:25 with 9 files).
     So whether it blocks depends on the binary's privacy history, which is why this showed up only now.

### Fix (`ac73f7a9`), regression test, stage

- `walkMatching` is now **asynchronous** (`fs/promises` readdir, which runs on libuv's worker pool) and **bounded**
  by the caller's `timeoutMs`/`signal`, as the ripgrep path is (60 s for the home index, 15 s in a workspace). On
  timeout it returns what it found so far, which is the same contract as a killed `rg`. What it searches and skips is
  unchanged.
- The cost that remains: a blocked `opendir` still occupies one libuv worker thread until the OS answers, and the
  first sandboxed command of a fresh agent dir waits up to 60 s. The partial index is then cached, so later commands
  don't wait (seen: `compile` 1 s).
- Regression test `pi-runtime/policy/discover-walk.test.mjs` (added to `npm test`): the walk without ripgrep yields to
  the event loop, and a directory whose listing never returns (injected `readdir`) costs only the timeout, with the
  other directories' hits returned; an abort ends it too. **Before the fix: 0/2** (run against HEAD's `discover.ts`
  exported to a scratch dir). **After: 2/2.**
- Synced into the stage (`policy/discover.ts`, `agy-driver/main.mjs`, `agy-driver/driver.ts`). A `cmp` pass over
  every overlapping stage file: identical to HEAD.

### Seen live after the fix (`agy-round4`, restarted on the fixed stage, data kept)

| What | Status | Shot |
|---|---|---|
| `ls -la` via Cypher's bash in an ordinary agy chat: `compile` settles after exactly the 60 s timeout (16:59:52 → 17:00:52); the blocked `opendir` is now on a worker thread (`uv__fs_work`), not the main thread; bash runs; answer "`ls -la` lists **4 entries**" (`.`, `..`, `calc.py`, `notes.txt`) | **seen** | `agy-round-4/08-bash-works-after-fix.png` |
| Background read-only reviewer (`async: true`) on agy: the child runs bash (`compile` 0.3–1 s, index cached), `read_file`, `read_inbox`; **its findings come back into the parent chat** (median wrong for even-length input, inconsistent empty-input errors, `average` fails on generators) | **seen** | `agy-round-4/09-background-subagent-answer-returns.png` |
| A synchronous subagent longer than agy's 3-minute MCP deadline | unchanged, owner decision (not touched) | — |

Live prompts in this addendum: 3, all in the new chat `agy-r4-bash`: two `ls`, one with the frozen driver and one
after the fix, then one background subagent. The old smoke chat's stuck turns ended when the instance restarted.

### Gates after the fix

| Gate | Result |
|---|---|
| pi-runtime `npm test` | 768 tests: **767 pass, 0 fail, 1 skipped** |
| agy driver suite (`driver.test.mjs`) | 74/74 |
| `discover-walk.test.mjs` | 2/2 (0/2 before the fix) |
| staged `driver.staged` + `policy-calls.staged` on the fixed stage | 6/6 (agy adapter 201/204 rows, 3 have no agy tool; fake SDK 204/204) |
| staged `bash.staged.test.mjs` (outside the sandbox) on the fixed stage | 3/3 |
| Rust | untouched by this addendum (the gates above stand) |

### Left as is

- `agy-round4` keeps `CYPHER_AGY_DRIVER_LOG` set in its plist, so the owner's driver lines land in
  `target/agy-round4/driver.log`. Remove that plist key and re-bootstrap to turn it off.
- A macOS privacy dialog for the dev binary may be waiting on the Mac mini's screen. Not checked.
- Not done, possible follow-ups (owner): give agy chats a ripgrep without a Pi run, so the index walk is fast and
  complete, or decide whether the home index should skip `~/Library`'s privacy-protected folders. Both change what
  the walk covers, so I did not make them unattended.
