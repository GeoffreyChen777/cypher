# Antigravity fixes, step 2: Node driver (N1, N2, R4, N5) and packaging

Branch `cypher/antigravity-fixes`, 2026-12-10/11 UTC. Commit only. Design: `docs/design/antigravity.md`
(§3 "Steering boundary", §Q2/§Q3 layer 1 "The owner decides inside the hook", "Cypher's tools on agy").

## Commits

| item | commit | failing-first test |
|---|---|---|
| N1 steer boundary | `e1d8c459` | driver: `steering (N1): agy streams the first answer on after the steer's early end_turn; Steered falls at agy's next model call` (reproduced the live split `'40. There' \| steered \| ' are around 300 species.'`); mapper: three `N1 steer boundary: …` tests |
| N2 owner Deny | `18013f3b` | `N2: the owner's Deny is a hook deny with the policy's reason; agy's turn goes on and nothing ran`, `N2: an owner who does not answer within the plugin's hook timeout …`, `N2: the hook's connection closing … withdraws the owner's question`, `N2: the hook budget comes from the installed plugin's hooks.json …` |
| R4 read-only tools | `bc85348f` | `R4 real policy: <tool> (read\|ask): …` (one per vector row; failed for view_file_outline, view_code_item, list_dir, grep_search, find_by_name) + `agy tool kinds: every toolKinds case of the vector` |
| N5 subagent tool | `de9fa1dd` | `N5: an agy chat runs Cypher's subagent tool through its MCP bridge …`, `N5: the agy runtime's Cypher tools are …` |
| test hermeticity | `a1c59310` | `real policy: the level changed to read-only while agy is alive holds the next write` (failed from ~00:02 UTC on; see below) |
| packaging | `dce729e8` | none (the script has no test of its own) |

## N1: steer split

- **Root cause.** agy answers the interrupted prompt's `session/prompt` with `end_turn` about 11 ms after the
  steer arrives (recorded in out1, turn 6). The model call in progress keeps streaming to its end, and agy
  reads the queued steer only at its next model call. The mapper emitted `steered` at that early reply, so
  the first answer's tail landed after the steer.
- **Fix.** The mapper records, per steer, whether a model call was streaming when the steer left. A model
  call on the wire is `[thought][message] usage_update [tool calls]`. `steered` goes in front of the first
  output of the next model call; if the turn ends with no further call, it goes just before `done`. The fake
  agy now streams across a steer the way agy does.
- **Clients (read, not seen on screen).** The engine writes the steer's user entry when the steer arrives
  (`steer.rs` → `write_user_prompt`) and keeps folding into the open assistant entry until `Steered`
  (`run_task.rs` `on_steered`). So the tail now stays before the bubble. No desktop or iOS change is needed.

## N2: owner Deny ended the turn silently

- **Mechanism, from agy's binary.** A rejected `request_permission` marks the step user-rejected
  (`policyguardian.IsStepUserRejected`, "[PolicyGuardian] Step %d: step was user rejected", "User rejected
  this step for execution."), and agy stops the run. A hook `deny` only fails the call ("Tool call denied by
  pre-tool hook: %s"). Not re-probed live: 0 agy turns were spent in this step.
- **Fix: the hook waits for the owner.** `AgyPolicy.hook` → `ownerDecision` awaits the same record
  `canUseTool` reads, then answers `auto_approve`, or `deny` with the library's own reason. Those are the
  same words Pi and Claude chats get. This is general: every decision that opens an owner question goes
  this way, not only writes or `.env`.
- **Fail-closed timing.** agy kills a hook after `hooks.json`'s `timeout` (int32 seconds), then falls back
  to its own policy. So the driver:
  - reads that timeout from the installed plugin (600 s when it has none, i.e. plugin 1.0.1);
  - gives the bridge a deadline just under it;
  - withdraws the owner's question just before that, answering `deny` ("did not answer within …");
  - withdraws the question when the hook's socket closes.
  Layer 4 now requires an allow, not just a record.
- **Plugin 1.0.2.** It raises the hook timeout to 86400 s. `MIN_PLUGIN_VERSION` stays 1.0.1: a 1.0.1 owner
  gets about 9 minutes, then the deny.
- **Not verified live.** I did not check that agy accepts a 24 h hook timeout with no other cap.
- `ClaudePolicy.canUseTool` now withdraws at once when its signal is already aborted.

## R4: read-only tools force-asked

- **Names from agy's binary** (its prompt: "use specialized tools such as grep_search, find_by_name,
  view_file, … list_dir"; schema structs: `list_dir` `DirectoryPath`, `view_file` `AbsolutePath`/`StartLine`/
  `EndLine`).
- **Policy table.** Added `list_dir`, `grep_search`, `find_by_name`, `view_file_outline` and
  `view_code_item` as Pi's `ls`/`grep`/`find`/`read`. A call with no readable path asks.
- **Transcript table.** It takes candidate args per field: `grep_search` → `search`, `find_by_name` →
  `glob`, the view tools → `readFile`. `list_dir` stays `unknown` (the proto has no listing kind).
- **Still asking.** `code_search` searches remote (Piper) code, and `read_terminal` is unknown, so both ask
  every call. Any other unknown tool still asks.
- **Vector.** 8 rows were added to `agy-acp-v1.json` `toolKinds`, each with a `policy` category. No Rust or
  iOS test reads `toolKinds`.
- **Left for step 3.** `tool-kinds-v1.json` (shared) has no rows for the new tools. I changed the mapper
  test's count check to the inverse direction instead.

## N5: subagent tool, and the tool lists compared

- **Fix.** `agy-driver/subagents.ts` wires the shared `subagents()` (`tools/subagent.ts`) into the driver's
  Cypher MCP server: `subagent`, `send_message`, `reply_message`; a child run gets messaging only. The driver
  gained `deliver()`.
- **No Rust change needed.** The agy spawn already sets `CYPHER_ENGINE_SOCKET`, `CYPHER_CHAT_ID` and
  (through `pi::apply_profile_env`) `CYPHER_ENGINE_CLIENT_MODULE` and `PI_SUBAGENT_ROLE`, as the Claude spawn
  does.
- **Tested against a fake engine only**, not a real one.
- **Open:**
  - no parent model is passed, so a child runs on its profile's model or the engine's default;
  - the background outbox is in memory only (not re-delivered after the driver closes);
  - `/orchestrate` and `/subagents` are not wired.
- **Tool list per runtime.** The table is in the design doc. Not on agy:
  - the file and shell tools: agy's own tools run them under the hook;
  - `ask_user`: agy's `ask_question` is the dialog;
  - `codemode`: a script would run Cypher's file and shell tools outside agy's loop and the hook.

## Test-suite finding: env leak

`driver.test.mjs` inherited the running Cypher chat's `CYPHER_ENGINE_SOCKET`, `CYPHER_CHAT_ID` and level
file. The test policy therefore asked the real engine for that chat's level, which was raised to
`danger-full-access` at about 00:02 UTC. From then on a test chat at workspace-write decided at full
access, and "the level changed to read-only holds the next write" failed. The library alone holds the
write (checked with a standalone script). The suite now drops every `CYPHER_*`/`PI_*` variable. The same
leak applies to the packaging script's staged suites; an env scrub there was written but not saved (the
command was stopped), so it is open.

## Packaging

- **What the flag was.** "touches `ios-chat2-heal`" came from the permission library's runtime-operand
  rule (`pi-runtime/policy/core.ts:4219`, "which `<program>` could be handed"). The script deletes through
  operands known only at run time (`rm -rf "$STAGE" "$ARCHIVE" "$META"`, `find … -exec rm -rf {} +`,
  `rm -rf "$path"`, from `OUT_DIR`). The rule matches those against every worktree in another chat's entity
  ledger, and chat b6000df8's ledger still records that it made `~/.cypher/worktrees/cypher/ios-chat2-heal`.
- **The script never touched it.** That directory no longer exists. It is not in `git worktree` metadata,
  and no file in this checkout (lockfile, symlink, npm config) names it. `bash -n scripts/package-pi-runtime.sh`
  trips the same rule, so I did not run it.
- **What would end the prompt:**
  - remove or close the stale ledger entry (the owner's/app's data, not touched here); or
  - teach the analysis that the operands are confined to `OUT_DIR` (policy work).
  The script cannot prove that from its text alone.
- **The real escape found and fixed (`dce729e8`).** The permissions e2e wrote its scratch in `~`. It now uses
  `OUT_DIR` under packaging (`CYPHER_STAGED_SCRATCH`). `KEEP_STAGE=1` keeps the unpacked stage.
- **Repackaged** with `KEEP_STAGE=1` before `dce729e8`; the run used that change's working-tree form. Output:
  `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` (+ `.tar.gz`, `.json`). Every staged suite passed,
  552/0. The orchestrator checked it against `a1c59310`'s agy-driver sources.

## Counts

- Full `npm test` (41 files, `--test-timeout=120000`, before the env fix): 740 tests, 739 passed. The one
  failure is the env-leak test above.
- agy suites after the fix: driver + mapper 96/96 (`--test-timeout=20000`).
- Packaging's staged suites: 552/0, including `agy-driver/driver.staged.test.mjs` from the stage.
- Orphan check (`ps -axo pid,command | grep -E 'hang.mjs|gate.sh'`): empty after every run since the fake
  agy kills a hook's process group, as agy 1.5.25 does.

## Facts in the brief that turned out wrong

- "agy keeps streaming the FIRST prompt's text … until that prompt's `end_turn`": wrong. The first prompt's
  `end_turn` comes at once (11 ms); the streaming continues after it.
- "Paths outside the project must still ask" (R4): not for reads. On Pi a non-sensitive read outside the
  project is allowed (`policy-calls-v1.json` case 105), and agy now decides exactly as Pi's read of the same
  path. Sensitive paths are never auto-approved.
- "a rejected ACP `request_permission` seems to end the turn": right, and the binary names the mechanism
  (PolicyGuardian user-rejected step).
- Packaging "touched another chat's worktree": it did not. The worktree is gone; the flag is the policy's
  runtime-operand analysis plus a stale ledger entry.
- "Rust change may be needed for N5": not needed; the engine env is already there.
- The baseline `driver.test.mjs` was "green" only while the running chat's level happened to be
  workspace-write.
