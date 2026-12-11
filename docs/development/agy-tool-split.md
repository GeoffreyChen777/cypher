# Antigravity tool split — step 2 of 2 (as built)

Date: 2026-12-11. Branch `cypher/agy-tool-split` (worktree `cypher-agy-tool-split`), commit only, nothing pushed.
Step 1 (probe): `f2a5f0b6`, [agy-tool-split-probe.md](agy-tool-split-probe.md). Design: [antigravity.md §Q3a, §Q4](../design/antigravity.md).

## What was built

- **No custom agent / `--agent`.** Step 1's NO-GO holds: a `tools:` whitelist also hides every client MCP tool
  (Cypher's bash, subagent, memory, goal, request_permission), keeps manage_task / list_resources /
  read_resource anyway, and an unknown agent name silently falls back to the default agent. agy keeps its
  default agent; the plugin's PreToolUse hook turns built-ins off.
- **One table** `AGY_POLICY_TOOLS` (`pi-runtime/agy-driver/policy-host.ts`): a row for every tool in the
  recorded tool list and every name agy 1.5.25's registry accepts. agy's own are decided as Pi's twin or
  allowed; the ones Cypher has its own of are denied with a reason (`AGY_POINTERS`) naming the Cypher tool.
  A tool with no row still asks the owner every call (fail closed, unchanged).
- **Cypher's `bash` over MCP** (`pi-runtime/agy-driver/runtime.ts` `AGY_CHECKED_TOOLS`): Pi's own checked bash
  (same handler → same `decideCommand`, Landstrip sandbox, filter proxy, `escalate`, judge, cards and "allow
  for this chat" grants as a Pi chat). The driver runs each command in a recorded process group
  (`claude-driver/pgroups.ts` `ProcessGroups`, pid file `CYPHER_AGY_PID_FILE` that Rust already sets and sweeps),
  so a call returns when its shell exits while a `cmd &` child keeps running; running groups are reaped on
  interrupt, all on close (`reaped` frame, already understood by the shared Rust session).
- **agy's scratch**: the conversation's artifact folder `~/.gemini/antigravity-cli/brain/<session>/` is added
  as the chat's scratch (`Permissions.addScratch`, new, `pi-runtime/policy/core.ts`) when a session opens
  (new, resume, fork), so agy's plans/walkthroughs (write_file/edit_file with `ArtifactMetadata`) and
  `generate_image` need no card. Another conversation's folder is not scratch (asks). A root rule, not a path hack:
  sensitive-file rules still apply inside it.
- **Prompt line** (`toolSplitNote`, first part of `_meta.antigravity.systemPrompt.append`): names the replacements
  for the tools actually offered ("run shell commands with mcp_cypher_bash (… run_command and manage_task are
  turned off …)", subagents, schedule → goal tools, request_permission, memory/history when offered).
- **Removed**: the `run_command`-as-bash path in the hook (`AgyPolicy.command`, the read-only escalation
  special case) and the invented names `list_directory`, `search_files`, `read_url` (never seen anywhere).

### The table as built

| agy tool | Owner | Decision | Pointer (reason the model reads) |
|---|---|---|---|
| read_file, view_file (alias in the registry) | agy | as Pi `read` | — |
| write_file, edit_file | agy | as Pi `write` / `edit`; own artifact folder = scratch (no card) | — |
| generate_image | agy | write into the artifact folder + read of each `ImagePaths`; no folder known → owner | — |
| search_web | agy | as Pi `web_search` (tool gate) | — |
| read_url_content | agy | as Pi `web_fetch` (retired in 1.5.25; harmless) | — |
| list_resources, read_resource | agy | `ServerName` `cypher` → allow; a server the chat passed → Pi tool gate `mcp__<server>__<tool>`; other → owner | — |
| ask_question, update_steps, update_focus, finish | agy | allow unasked | — |
| view_file_outline, view_code_item | agy | as Pi `read` (not in 1.5.25's registry) | — |
| `mcp_<server>_<tool>` (owner server) | owner | Pi tool gate (unchanged) | — |
| `mcp_cypher_<tool>` | Cypher | allow in the hook; the tool's handler decides at execution | — |
| run_command, command_status, send_command_input | Cypher | deny | run_command is turned off in Cypher. Run shell commands with mcp_cypher_bash (Cypher's bash: same sandbox and approvals as the rest of this chat). |
| manage_task | Cypher | deny | Background tasks are turned off in Cypher. Start a long-running command with mcp_cypher_bash using `&` (it returns at once) and stop it with `kill <pid>` through mcp_cypher_bash. |
| invoke_subagent, define_subagent, manage_subagents, send_message, manage_inbox, swarm | Cypher | deny | Antigravity's own subagents are turned off in Cypher. Delegate with mcp_cypher_subagent (Cypher's subagents run as their own chats; their messaging tools come with it). |
| run_workflow | Cypher | deny | run_workflow is turned off in Cypher. Run scripts with mcp_cypher_bash; delegate parallel work with mcp_cypher_subagent. |
| schedule | Cypher | deny | schedule is turned off in Cypher. To keep working until a goal is met use Cypher's goal tools (mcp_cypher_goal_*); recurring or timed work is set up by the user as a Cypher routine. |
| ask_permission, ask_custom_permission, list_permissions | Cypher | deny | Antigravity's permission tools are turned off in Cypher. Ask for file access with mcp_cypher_request_permission; a command that needs more runs again through mcp_cypher_bash with `escalate`. |
| list_dir, grep_search, find_by_name | Cypher (bash) | deny | This tool is turned off in Cypher. List, find and search files with mcp_cypher_bash (`ls`, `find`, `rg`). |
| search_marketplace, list_plugin_accounts | — | deny | The plugin marketplace and plugin accounts are not available in Cypher. |
| browser, browser_subagent | — | deny | There is no browser in Cypher's Antigravity chats. Use search_web, or fetch a page with `curl` through mcp_cypher_bash. |
| any other name | ? | the owner, every call | — |

Cypher MCP tools offered to an agy chat (`mcp_cypher_*`): **bash** (new), request_permission, goal_complete,
goal_blocked, goal_wait, subagent + its messaging tools (a child run: messaging tools only), the app's workspace
bot tools and memory/history tools when the engine passes their modules (unchanged). Not added: ls/grep/find
(step 1: bash covers them), read/write/edit (agy's own), ask_user (agy's ask_question is the dialog),
codemode (Claude-only).

`grep_search` / `find_by_name` / `list_dir` were Pi-like reads since R4 (2026-12-10). Evidence for denying them now:
1.5.25's registry logs them `deprecated and has no effect` and the default agent does not list them (step 1), so
the row never fires on 1.5.25; should an older/newer agy offer them, the pointer sends the model to bash, which
works, instead of a no-op tool. Reads stay harmless either way.

### Plugin: unchanged

`pi-runtime/agy-plugin/hooks.json` matches `.*`: every tool, built-in or MCP, already reaches the driver, and every
decision is the driver's. So the plugin stays **1.0.2**, `MIN_PLUGIN_VERSION` stays **1.0.1**, no Reconnect is
needed, and the owner's installed `cypher-antigravity` 1.0.2 was neither changed nor reinstalled (the live check
ran against it).

### Children of an agy chat: NOT moved to agy (open, deliberately)

They still run on Pi. The engine change itself fits (`crates/engine/src/host/workspace_host/entities.rs`
`child_launch`: a parent whose runtime marker is `antigravity` → `HarnessId::Antigravity`, the parent's model, the
`antigravity` runtime marker; `rpc/chats.rs` already takes the harness from the child row; the agy harness already
applies the child profile env, so the driver's `agySubagents` would give the child its messaging tools). Not done
because a child would then **exceed its profile**: the agy start frame carries the profile's `tools` allowlist
(`crates/harness/src/agy.rs` `start_config` → `tools`), but the agy driver ignores it (`StartConfig` has no
`tools`), so a read-only profile (bundled `planner`, `reviewer`) would get agy's write_file / edit_file and Cypher's
bash. Doing it right needs a Pi-name → agy-tool allowlist in the hook (deny every agy tool and `mcp_cypher_*` tool
outside the profile's list; `readonly` → no write/edit/generate_image and bash at read-only), plus engine tests.
That is a design step of its own; recommended next.

## Probe results used (step 1)

Whitelist NO-GO; MCP tools eager as `mcp_<server>_<tool>` + `toolSummary`; a hook deny reason reaches the model
and it switched after one deny; `generate_image` writes `~/.gemini/antigravity-cli/brain/<sessionId>/`; the default
agent's tool list (fixture); registry accepted / deprecated / unknown names; `update_focus`, `generate_image`,
`finish` are not in the default agent's list.

## Commits

- `4ebb0812` — table, bash over MCP, process groups, artifact scratch, prompt line, fixture test, vectors
  (agy-acp-v1 `toolKinds` policy column, tool-kinds-v1 agy rows, policy-calls bash pair → `mcp_cypher_bash`).
- (this commit) — Rust agy decoder drops agy's `toolSummary` from generic calls too (found by the new
  tool-kinds rows: Node stripped it, Rust kept it), design doc §Q3a/§Q4, this report.

## Gates (counts at the commits above)

| Gate | Result |
|---|---|
| `npm test` (pi-runtime, scrubbed env) | 750/750 |
| agy driver + mapper + fixture (`node --test --test-timeout=60000`) | driver 68/68; mapper + agy-tools 38/38 |
| staged (`policy-calls.staged.test.mjs` + `driver.staged.test.mjs`, own stage `target/package/…1.5.2.8`) | 6/6; agy adapter 201/204 rows match (3 rows have no agy tool now: ls/grep/find pairs), fake SDK 204/204 |
| Rust harness lib (incl. `tool_kinds_vectors`) / `--test agy` | 121/121 / 14/14 (first run failed on the new rows: the `toolSummary` divergence, fixed) |
| Rust doc old-client decode (reads tool-kinds-v1) | 6/6 (agy_old_client_decode 2, old_client_decode 4) |
| Rust cypher-ui agy / tool_kinds vectors (`-- agy tool_kinds`) | 5/5 |
| `cargo fmt -p cypher-harness --check`, `cargo clippy -p cypher-harness --all-targets -D warnings` | clean |
| iOS `ToolKindsChipTests` + `TopicTimelineTests` (own simulator `agy-tool-split` 2AFBEFC0-…, deleted afterwards) | 11/11 |

Not run: the whole iOS suite, engine tests (no engine change), cypher-ui's full suite (only its vector tests read the changed files).

The staged agy half needed one test fix: Cypher's bash handler now runs for the 199 bash rows, so the test chat got
the driver's `bashOperations` (process groups, the suite's shell that runs nothing) and a `sessionManager`.

Hang of the first run (12:23 UTC, killed 13:3x by the orchestrator): not a product hang. Both hangs were failing
tests leaking handles — the N2 test's spawned hook child (its run_command no longer asks, so the test failed
before killing it) and later a failed assertion that skipped `answerAll`'s `clearInterval`. HEAD's suite exits
cleanly (68/68, checked in a copy); after the test fixes this branch's does too. Every later run had a wall-clock limit.

## Live check on the desktop (seen) — own dev instance `agy-split`

Rig: dev instance `agy-split` from this worktree's `target/debug/cypher` (`development,dev-capture`), started as a
one-shot launchd job `dev.cypher.agy-split` (RunAtLoad, KeepAlive false, AbandonProcessGroup true, clean env,
`CYPHER_HARNESS=pi`, `CYPHER_PI_RUNTIME_DIR` = this worktree's stage `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64`,
plist `target/agy-split/dev.cypher.agy-split.plist`). Via `rpc_probe`: permission control ON with every approval
`ask`, Antigravity enabled (status: plugin `connected`, installed 1.0.2 = wanted 1.0.2, signed in, permission control
`on`), a Pi provider `mockpi` (a scratch OpenAI-compatible mock, `target/agy-split/live/mockllm.mjs`) for the subagent
child, a project in this session's scratchpad (outside every repo) and one chat created as `antigravity` /
`gemini-4-hydrogen` / low. Prompts queued over RPC; cards clicked through dev-capture. **3 prompts.** Started 14:06,
stopped 14:12 UTC (`dev-instance.sh stop all`, `launchctl bootout`, mock stopped; nothing of mine left running).

| Shot | What it shows | Status |
|---|---|---|
| [s2-turn1.png](agy-tool-split/s2-turn1.png) | The agy chat (agy mark on the tab) mid-turn: "Ran 1 command · edited 1 file · read 1 file · updated todos" and **Pi's own permission card** for Cypher's bash: "Data leaves this machine — Run `git push origin main` outside the sandbox", the agent's purpose, "Allow for this task would allow `git push …`", Deny / Deny and stop / Allow for this task | **seen** |
| [s3-after-deny.png](agy-tool-split/s3-after-deny.png) | After clicking Deny: the turn goes on and the model reports the library's reason ("The user denied running this outside the sandbox …"); composer shows Gemini 4 Hydrogen · Low | **seen** |
| [s4-group-open.png](agy-tool-split/s4-group-open.png) | The turn's rows: `Todo 2/3 done` (update_steps, no card), `Read …/notes.txt` ✓ and `Write …/check.txt` ✓ (**no card for in-project read/write**), `Run git push origin main — Denied` (Cypher's bash as an exec row) | **seen** |
| [s5-turn2.png](agy-tool-split/s5-turn2.png) | Subagent + schedule request: the model called **`mcp_cypher_subagent`** (agent actor), a child chat started on Pi and its error came back as the tool's result; for the reminder it called no tool and said `schedule` is turned off in Cypher, pointing at the goal tools | **seen** (schedule steered); child answer **not seen** |
| [s6-turn3.png](agy-tool-split/s6-turn3.png) | Third try with the mock served as a reasoning-capable model: the child again failed in Pi's setup | child answer **not seen** |

Why the child's answer was not seen (rig, not the split): the bundled `actor` profile asks for `thinking: max`, and
Pi's harness refuses a child whose model cannot run that level (`pi selected thinking level off/high instead of
requested max`, `crates/harness/src/pi/session/setup.rs`). My mock model had no thinking levels (then only up to
high). The path up to the child is seen: agy → hook allows `mcp_cypher_subagent` → Cypher's subagent tool →
`StartSubagent` → a Pi child run → its result back into the agy turn. Note for later: a subagent run on a model
that lacks the profile's thinking level fails outright instead of falling back; that is Pi's existing check and
holds for Pi parents too.

Also seen once, caused by the rig: after turn 2 had ended, I re-saved the Pi provider (to change the mock's
model). The engine ended the chat's session ("ending session so the next turn loads updated Pi packages") and
logged "re-dispatching steer orphaned by a dying run". Turn 2's prompt then ran a second time, so its answer appears
twice in s6. That is the engine's steer re-dispatch, not the tool split. Worth a look (a finished prompt should not
be re-dispatched), but not investigated here.

Not seen on the desktop: generate_image, update_focus (not in agy's default toolset), the artifact-folder write,
MCP resources, memory (this rig gives no memory module), a background `&` job (seen in the driver-level run below).
The instance's Pi also listed the owner's Claude CLI provider as connected. It was never used: the subagent's
model was always named explicitly as the mock.

## Live check — driver level (seen, earlier)

Rig: `target/agy-split/live/live.mjs` (not committed) runs this worktree's **staged** driver (`main.mjs`) against the owner's
real agy 1.5.25 and its installed plugin 1.0.2 (untouched), the real permission library with permission control
ON in a scratch agent dir, a scratch project in this session's scratchpad (outside every repo),
`gemini-4-hydrogen` at thought level low. **2 prompts.** No engine and no UI (the desktop run above came later).
Frames: scratchpad `live1/frames.jsonl` (not committed).

Seen:
- read_file and write_file inside the project: hook `auto_approve`, no card.
- The model used **mcp_cypher_bash from the first command on** — no run_command attempt at all (the prompt line
  did it; step 1 needed one denied call). `npm test` → "3 passed".
- Background job in **one** bash call: `python3 -m http.server 18779 &`, `curl` → 200, `kill` — the call returned;
  no server left afterwards.
- `update_steps` ran unasked (live plan rows, results resolve the plan).
- schedule request: the model said it is turned off and pointed at Cypher's goal tools (it never called
  `schedule`: the prompt line steered it).
- subagent request: the model called **mcp_cypher_subagent** (not invoke_subagent); it failed with "Cypher engine
  unreachable" because this rig has no engine — expected; a child answer was not seen.
- `git push origin main` with `escalate`: Pi's own card ("Run this dangerous command outside the sandbox?",
  kind `escalate`, options Allow for this task / Deny / Deny and stop) → Deny → the model reported the reason.
- Not seen: update_focus (agy's default agent has no focus tool — the model said so; matches the fixture), memory
  (no memory module without an engine), finish, generate_image, the artifact folder write, MCP resources
  (tested only), "allow for this chat" grant reuse in a second command (tested-only via the shared handler).
- Cost: first turn 78.9k input tokens over its model calls, second 34k (free tier). Cypher's bash adds its long
  description + guidelines to every agy session (the same text a Pi chat gets).

## What is left

1. Children of an agy chat on the agy model (see above; needs the profile allowlist in the hook first).
2. A subagent child's answer on screen (needs a real Pi model whose thinking levels cover the profile's, e.g.
   `actor` = max). The desktop card, rows, Deny and schedule steering were seen (above).
3. Whether agy has an MCP call timeout that a long owner wait inside Cypher's bash (a card left open) would hit —
   not tested (before, owner waits happened in the hook, whose 24 h timeout the plugin sets).
4. agy memory: still no memory tool in 1.5.25; whether agy writes memories by itself (`MEMORY_WRITE_MODE_*`
   strings) to a known folder is not found — no deny row for a memory folder (no path evidence).
5. `call_mcp_tool` (lazy MCP) has no row (unknown in the registry, never seen): it would ask the owner.
6. Release: needs a Runtime release only (driver + policy + tools); no plugin, desktop or iOS change.
   The Rust decoder fix only affects history decoding parity.

## Wrong in the brief or in step 1's doc

- Brief: "`tool-kinds-v1.json` lacked agy rows" — it had 13 agy rows; it lacked the R4 rows and every tool
  from the fixture. Removed 2 invented names, added 27 rows (38 agy rows now).
- Brief: "reuse Pi's bash policy path" through the hook — the hook path (`AgyPolicy.command` running
  `decideCommand` for run_command) was the old way; the reuse that fits is Pi's whole bash **tool** over MCP
  (handler decides, as on Claude). The hook's command path is gone.
- Brief: "sed only if it is a real separate tool" — it is not (unknown in the registry); no row.
- Brief: "workspace bot tools — add what's missing that exists for Pi" — nothing missing: bot and memory tools
  were already offered when the engine passes their modules; orchestrate is a command, not a tool, and agy chats
  do not run Cypher's `/orchestrate` (unchanged).
- Brief: "manage_inbox" is not a valid name in 1.5.25's registry (unknown); it has a deny row anyway.
- Step 1 doc: "no prompt line was tested" — now seen: with the line, the model used Cypher's bash without a
  single denied run_command (one sample).
- The policy-calls vector's bash pair named `BypassSandbox` (inferred) as agy's escalate flag; moot now (agy runs
  no command).
- A real bug the new rows found: the Rust agy decoder kept agy's `toolSummary` in generic calls' input while the
  Node driver stripped it (fixed in Rust).
