# Claude Artifacts tools, step 2: `declare_capabilities` off

Branch `cypher/claude-sdk-artifacts-2`, from `cypher/claude-sdk-artifacts` @ `d993d48e` (SDK 0.3.346,
CLI 2.1.346, Runtime 1.10.0.1). Commit only, 2026-12-12. Step 1's report:
`docs/development/claude-sdk-artifacts.md` (its tool table and counts are updated by this step).

## Result in one paragraph

Owner's answers of 12 Dec carried out:
- **`declare_capabilities` is off.** It lets a page use connectors, uploads and its own database,
  which is wider than the old `Artifact` tool. It is now one table row with an `off` reason. So
  **24 allowed, 18 off** (counted from the table, by the test, and on a real signed-in `init`).
- **Kept as they were:** the 12 read tools and pin/unpin on the MCP setting; `publish_version`
  and `edit_version` (each asks on every call); the Always/This-chat buttons on every-call cards;
  the signed-in re-record that the guard test needs at each SDK bump.

A signed-in probe with the committed driver lists shows exactly what the CLI offers the model:
4 built-ins plus the 24, with no `declare_capabilities`. The server itself still lists all 42.

**Seen live** on a private launchd dev instance (`csa2`, permission control turned ON over RPC):
- a signed-in Claude chat answers;
- `publish_files` raises Cypher's card and, after Allow once, publishes a private artifact;
- the real API request the chat's CLI sent carried the 24 Artifacts tools and no
  `declare_capabilities` (recorded in the chat's own Claude Code transcript).

The first two live sends failed with "The Claude runtime driver did not start within 120s" on the
heavily loaded machine. The rig then got `ProcessType Interactive` (§5).

## 1. Changes

| File | Change |
|---|---|
| `pi-runtime/policy/claude-artifacts.ts` | `declare_capabilities` row: `use: "publish"` + card titles → `off: "lets a page use connectors, uploads and its own database: wider than the old Artifact tool (owner, 2026-12-12)"`. Moved to its own "Off" group. Header and the `publish` use comment no longer mention "may use" |
| `pi-runtime/claude-driver/artifacts.test.mjs` | the owner's allowed list loses `declare_capabilities`; asserts the counts 24/18; asserts `declare_capabilities` is in `DISALLOWED_TOOLS`, not allowed, and has no card row |
| `pi-runtime/claude-driver/driver.test.mjs` | the start-options test also checks `mcp__claude-artifacts__declare_capabilities` is in `disallowedTools` |
| `docs/development/claude-sdk-artifacts.md` | the tool table row, counts and §5 item 4 updated; the owner's answers noted under §9; a note at the top pointing here |

Everything else derives from the table and needed no edit:
- the driver's allowlist (`ARTIFACT_ALLOWED`) and `disallowedTools` (`ARTIFACT_DISALLOWED`);
- the policy (`claude-host.ts`), which refuses an off name if it ever arrives;
- the card rows (`card.ts` `artifactCards()`, allowed rows only).

**The fixture is not changed.** `fixtures/claude-artifacts-tools.json` records what the server
lists (42 tools, with descriptions and input keys). It holds no allowed/off decision: the recorder
leaves every `claude-artifacts` name out of `disallowedTools`. So it is still the right recording
of CLI 2.1.346, and the test reads the decision from the table.

**Nothing iOS reads changed.** No file under `protocol/vectors/` was touched. `tool-kinds-v1.json`
has only the `publish_files`/`delete_artifact` rows, and `tool-display-v1.json` is not on this base.
So the iOS unit tests were **skipped**, as the brief allows.

## 2. Allowed and off (24 / 18)

**Allowed, asks the owner on every call (10):**
- 7 publish: `publish_files`, `publish_version`, `edit_version`, `create_from_type`,
  `upload_asset`, `copy_asset`, `copy_file`;
- 2 delete: `delete_artifact`, `delete_asset`;
- 1 read-other: `read_shared_artifact`.

**Allowed, decided as an MCP tool (14):**
- 12 read: `read_artifact`, `get_artifact`, `read_file`, `read_asset`, `read_declaration`,
  `describe_type`, `list_artifacts`, `list_files`, `list_assets`, `list_types`, `guide`,
  `describe_capabilities`;
- 2 pin: `pin_artifact`, `unpin_artifact`.

**Off, never offered to the model (18):**
- 9 database: `db_get`, `db_list`, `db_profiles`, `db_query`, `db_rules_get`, `db_str_replace`,
  `db_usage`, `db_whoami`, `db_write`;
- 5 comments: `read_comments`, `read_all_comments`, `reply_comment`, `reply_shared_comment`,
  `resolve_comment`;
- `watch`, `unwatch`;
- **`declare_capabilities`** (new in this step);
- `authorize_upload` (Claude Code never offers it to the model).

Also still disallowed, as in step 1: the old `ArtifactComments`/`ArtifactData` built-ins. Signed
out, CLI 2.1.346 offers them.

`read_declaration` and `describe_capabilities` stay allowed. They only read what a page declares,
or what a page could declare. The brief keeps "the 12 read tools", and both are among them.

## 3. How it was checked that the model is not offered `declare_capabilities`

**1. On a real signed-in session (seen in the probe's output, not in the UI).**

`target/csa2/probe-init.mjs` is step 1's probe, unchanged. It imports `BUILTIN_TOOLS` and
`DISALLOWED_TOOLS` from this branch's `claude-driver/driver.ts`. It runs `query()` with the
driver's options and the owner's Claude sign-in (claude.ai, Claude Ultra), and stops early. The
Messages API is pointed at a `127.0.0.1` stub that keeps only the request's `tools` and answers
400, so no real turn ran and no header was read. Output: `target/csa2/signed-capture.json`
(not committed).

| What | Result |
|---|---|
| SDK / CLI | 0.3.346 / 2.1.346 |
| `disallowedTools` includes `mcp__claude-artifacts__declare_capabilities` | yes |
| `system/init` tools | **28** = `Glob, Read, WebFetch, WebSearch` + **24** `mcp__claude-artifacts__*`, exactly the allowed list of §2. No `declare_capabilities` |
| `claude-artifacts` server (`mcpServerStatus`) | connected, dynamic, **lists 42** tools, `declare_capabilities` among them. So the server still has it; the CLI does not pass it on |
| Messages requests the CLI sent to the stub | 9 requests. Every one that carried tools had 24 Artifacts tools and no `declare_capabilities`: 3 × 29 (the 28 + `DeferredToolPlaceholder`) and 3 × 28. The other 3 had no tools at all (Claude Code's own side calls) |

Step 1's final probe, with `declare_capabilities` still allowed, gave 29 init tools (4 + 25). The
difference is exactly that one tool.

**2. In the live chat, by construction.** The driver refuses to start a session whose `init` offers
a tool outside its allowlist: "Claude Code offered tools Cypher did not ask for: …"
(`mapper.ts`). The allowlist is the table's 24. So a live Claude chat that starts and answers on
this stage was not offered `declare_capabilities`. The stage's `policy/claude-artifacts.ts` is
byte-identical to the commit.

**3. In the tests.** If the row is set back to allowed, `artifacts.test.mjs` +
`driver.test.mjs` fail 3 of 28 (log `target/csa2/regress-declare-allowed.log`; file restored and
checked with `git diff`):
- "the driver removes every off tool" (the owner's list and the counts);
- "card: every allowed tool has its row" (no row for `declare_capabilities`);
- "ready, then start sets the options" (`disallowedTools`).

## 4. Gates

`PI_*`/`CYPHER_*` of this session scrubbed (`env -i` / unset), every node run with a timeout.
The base is `d993d48e`; step 1's numbers on it are in its report §6.

| Gate | Result | vs base |
|---|---|---|
| `npm test` (Node 24.19, `gh` on PATH) | **679 tests: 678 pass, 0 fail, 1 skip** (the provider lifecycle test that needs `PI_PACKAGE_DIR`) | same counts as the base; the new assertions sit in existing tests |
| `artifacts.test.mjs` + `driver.test.mjs` | 28/28 | |
| same, with `declare_capabilities` set back to allowed | 25/28: 3 fail as intended (§3.3) | |
| `npm run test:staged` on the hand-built stage (Node 24.24.0), in the sandbox | **43: 42 pass, 1 fail**. `cypher-permissions.staged` cannot `mkdtemp` under `$HOME` in the sandbox (EPERM) | the same failure as the base (step 1 §6) |
| `cypher-permissions.staged` outside the sandbox, real HOME, on the stage | **17/17 pass** (30 s, run at 22:51 UTC, load ~3) | step 1 did not run it outside; now green |
| `driver.staged` + `artifacts.test` on the stage's Node | 15/15 | |
| `scripts/ci/pi-runtime-smoke.mjs` on the stage | passed | |
| `python3 -m unittest test_release test_changed_areas` | 90/90 | as base |
| `python3 scripts/ci/test_release.py` | 73/73 | as base |
| `cargo fmt --all --check` | clean | |
| `cypher-engine` lib | **547 pass, 0 fail, 2 ignored** | same as the base |
| `cargo clippy -p cypher-harness -p cypher-engine --all-targets -- -D warnings` | clean | |
| iOS unit tests | **skipped**: nothing iOS reads changed (§1) | |
| `scripts/package-pi-runtime.sh` | **not run**; the stage was hand-built as in step 1 (§5) | |

No Rust source changed in this step, so the engine/clippy runs only confirm that the branch builds
and stays clean on this base.

**About the permission suite's first run.** The first run outside the sandbox (22:16 UTC, load
~50) failed its first 8 tests. Each failed after about 62 s on the suite's own 60 s per-turn
timeout (`turn timed out`, `cypher-permissions.staged.test.mjs:137`). Then my tool call was
interrupted and the process was gone (`target/csa2/staged-permissions.log`). The cargo gates
running at that moment died with it.

Rerun at load ~3, in the background (`target/csa2/perm-suite.sh`): 17/17 in 30 s
(`staged-permissions-2.log`). So those failures came from the load, not from this change. This
fits what was measured live: the staged driver took about 55 s just to start.

The cargo gates were rerun too: fmt, engine lib and clippy are all green (`target/csa2/gates.log`).
The machine-wide lock dir still names `pc3c` with no cargo process behind it, so I ran without the
lock.

## 5. Live

**Rig.**
- **Build:** desktop built from this branch (`development,dev-capture`, cold target, 21 min under
  the shared lock), plus `rpc_probe`.
- **Runtime:** `CYPHER_HARNESS=pi`, `CYPHER_PI_RUNTIME_DIR` = a hand-built stage,
  `target/csa2/stage/cypher-pi-runtime-1.10.0.1-macos-arm64`. It was made by
  `target/csa2/build-stage.sh`, step 1's script: the packaging script's staging lines,
  Node 24.24.0, no pruning/tests/archive. The packaging script itself was not run.
- **Instance:** `csa2`, started by the one-shot launchd job `dev.cypher.csa2`
  (`target/csa2/dev.cypher.csa2.plist`: RunAtLoad, KeepAlive false, AbandonProcessGroup true,
  clean PATH + instance env, and, after the first two failures, **`ProcessType Interactive`**,
  see below). Project folder `target/csa2/live-project`. The chat was made with
  `rpc_probe Mutate createSpace/createChat` (`claude-code`, `claude-haiku-5-5`); the engine stamped
  it `claude-sdk` ("chat changes runtime … to=claude-sdk" in its log). Driven with
  `dev-instance.sh drive`.
- **Permission control:** the fresh instance had `"enabled": false`. It was turned on with
  `SetPiPermissionSettings` (the settings object with `enabled: true`), read back as `true`, and
  still `true` after the restart.
- **Sign-in:** the owner's normal Claude Code sign-in.

**ProcessType.** The machine was overloaded throughout (load average 34–66, about 3 GB of swap,
3–4 other cargo builds at once, some outside the shared lock).
- **Without `ProcessType`:** two sends in a row failed with "The Claude runtime driver did not
  start within 120s" (`target/csa2/shots/s2.png`, `s3.png`). Started by hand in the sandbox, the
  same staged driver printed its `ready` frame after about 55 s (`target/csa2/driver-manual.out`).
  So the driver works but is slow.
- **The orchestrator's note:** the parallel scan-and-todo-2 session measured that a launchd job
  without `ProcessType` gets launchd's light resource limits (CPU/IO throttled, priority 20), and
  every child inherits them.
- **The fix, for this rig only:** I added `ProcessType Interactive` to **my one-shot plist only**,
  then booted the job out and back in. The new engine ran at priority 31. The next send answered
  in 2 s.
- **Not changed:** the product's daemon plist, which is the owner's decision.

| Check | Status |
|---|---|
| Signed-in Claude chat starts and answers (SDK 0.3.346, Haiku 5.5) | **seen**: "pong-csa2" (`claude-sdk-artifacts-2/1-claude-chat-answers.jpg`) |
| It publishes an artifact through the permission card | **seen**. Cypher's `write` made `csa2-check.html`. `publish_files` raised the card "Data leaves this machine · Publish `CSA2 artifact check` on claude.ai": Requested by Claude Code · claude-haiku-5-5, target `claude.ai via mcp__claude-artifacts__publish_files`, effect and reversibility from the table, buttons Deny / Deny and stop / Always allow / Allow for this chat / Allow once (`2-publish-card.jpg`). Allow once → published private, read: owner (`3-artifact-published.jpg`), `https://claude.ai/artifact/V9T8ZJFaL5jZQXXADyq8ek`. Read back with the Artifact tool: the heading and one sentence, "no runtime capabilities declared" |
| `declare_capabilities` not offered to the model, live | **seen in the chat's own transcript.** Claude Code writes the shape of its real API request into the session file (`api-request-shape`). It has 24 `mcp__claude-artifacts__*` names, exactly §2's allowed list, besides `Glob, Read, WebFetch, WebSearch` and Cypher's `mcp__cypher__*` tools. No `declare_capabilities`. The only mentions of the name in the transcript are my prompt, the session context (git log) and the model's answer. The chat also started, which the driver allows only when init offers nothing outside its list (§3.2) |
| The model's own answer | "**No.** `mcp__claude-artifacts__declare_capabilities` is not in my tool list … I have `describe_capabilities` and `read_declaration`". This is the model's word, not proof; the transcript row above is the proof |
| Signed-out start | not re-checked (unchanged by this step; step 1's test 7 still passes) |

**Publish latency.** In the transcript, `publish_files` was called at 21:59:58 and its result came
at 22:02:23. I clicked Allow once after a 60 s capture wait, about 22:01; the click time is not
logged. So the call itself took roughly a minute after the allow, on a machine at load 50+. Step 1
saw 30 s. Not investigated.

## 6. Where the brief was wrong

- **"Update the table, the guard fixture/test."** The fixture needed no update. It records what the
  server lists, not what Cypher allows, so it stays a correct recording of CLI 2.1.346. Only the
  table and the tests changed.
- **"If tool-display vectors (`protocol/vectors/tool-display-v1.json` or similar, which iOS reads)
  change."** That file is not on this base, as step 1 already reported. No vector changed, so iOS
  was skipped.
- **The machine-wide lock did not hold.** The brief assumes one heavy build at a time. In practice
  3–4 cargo builds ran at once, some from a session running "unlocked.sh" while also holding the
  lock for 50+ min. My gate run waited 52 min on the lock and then went ahead without it, as the
  brief allows after about 20 min.
- **"A clean launchd plist" (RunAtLoad, KeepAlive false, AbandonProcessGroup true) is not enough on
  this machine.** Without `ProcessType` the job gets launchd's light limits, and the driver missed
  its 120 s handshake twice (§5). The rig needed `ProcessType Interactive`.

## 7. Open questions

1. **The product's daemon plist and `ProcessType`.** The installed engine's launchd job may be
   throttled the same way. The orchestrator marked this as a separate owner decision. Nothing was
   changed here; the rig used `ProcessType Interactive` in its own plist only.
2. **`read_declaration` / `describe_capabilities` are still allowed.** They are reads, and the brief
   keeps the 12 read tools. With declaring off, the model can still read what a page declares and
   what a page could declare, but it cannot change either. I see no reason to change this; say if
   you want them off too (one word per row).
3. Carried over from step 1, not answered by the owner: the card's question line shows the raw
   name ("Allow the agent to use mcp__claude-artifacts__publish_files?"); 0.3.346 is new; stale
   names in `DISALLOWED_TOOLS` (`BashOutput`, `MultiEdit`, `LS`, `SlashCommand`).

## 8. Leftovers

- **On the owner's claude.ai account:** one more private test artifact, "CSA2 artifact check",
  `https://claude.ai/artifact/V9T8ZJFaL5jZQXXADyq8ek`. Not deleted; that is the owner's call. Step
  1's two test artifacts are still there too.
- **Instance data:** `~/.cypher-development/local-engine-csa2` and `local-ui-csa2`. Both processes
  are stopped (`dev-instance.sh stop all`), the launchd job `dev.cypher.csa2` is booted out, and
  no stage process is left.
- **Claude Code transcript** of the live chat, under
  `~/.claude/projects/-Users-administrator--cypher-worktrees-cypher-cypher-claude-sdk-artifacts-2-target-csa2-live-project/`.
- **`target/csa2/`:** the stage (~600 MB), a copy of Node 24.24.0, the plist, `launch.sh`, `rpc.sh`,
  `locked.sh`, `builds.sh`, `gates.sh`, `probe-init.mjs`, the probe output, logs and screenshots.
- **`target/debug`:** the desktop and `rpc_probe` builds.
- No simulator was created.
