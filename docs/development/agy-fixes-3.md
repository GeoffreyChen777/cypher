# Antigravity fixes 3 — children on agy, schedule → routines, agy's commands, call_mcp_tool, re-run prompt

Date: 2026-12-11. Branch `cypher/agy-fixes-3` (worktree `cypher-agy-fixes-3`, from `cypher/agy-tool-split` @ `b925c649`).
Commit only, nothing pushed. Owner's instruction: "修复这些问题" (fix these, generally: tables, not special cases).

## Commits

| sha | subject |
|---|---|
| `416481e3` | a child runs on its parent's runtime and model (agy too); one child tool list for Pi, Claude and agy |
| `fa2ce03b` | agy driver holds a run to its tool list; schedule -> routines; agy's commands as one table; call_mcp_tool decided as its call; a parked send gets its Steered line |
| `69dac934` | the profile denial lists the agy tools a run has, without call_mcp_tool (decided as its call) |
| (this report) | report |

`416481e3` (engine: agy children) and `fa2ce03b` (driver: profile limits) must ship together: with the engine change
alone an agy child would run unlimited. They are one Runtime + desktop release; neither is useful without the other.

## 1. Children of an agy chat run on agy, held to their profile

**Where the gap really was — two places, neither in the driver's subagent tool:**

1. The engine: `crates/engine/src/host/workspace_host/entities.rs` `child_launch` inherited the runtime only for a
   native Claude parent; every other parent's child went to Pi (and got the parent's model only when the parent's
   config was Pi). The subagent tool and `StartSubagent` pass no model when the profile names none, by design.
2. The harness: the agy start config's `tools` came from `crate::pi::locked_tools`, which is `None` for a child —
   so even a child started on agy would have told the driver nothing about its profile. (And the driver ignored
   `tools` anyway, see below.)

**Changed (one rule for every runtime):**

- `child_launch` (entities.rs): with no model named by the call or profile, the child runs where the parent's
  conversation lives — the parent's runtime marker via `session::native::chat_runtime`: native Claude → native
  Claude child, Antigravity → Antigravity child (row marker `antigravity`), else Pi; the parent's model only when
  the parent's config is on that same runtime. A model the profile names still runs on Pi (unchanged).
  `ChildLaunch.native: bool` became `runtime: Option<&'static str>` (the marker).
- `crates/harness/src/pi/spawn.rs`: `child_tools` (the child's profile list + messaging tools + memory tools when
  the run has memory + `request_permission` beside file tools) and `run_tools` (a locked run's list, else a
  child's). Pi's `--tools`, the Claude driver's `tools` (`claude/spawn.rs`) and now agy's start config `tools`
  (`agy.rs`) all use it — Pi's and Claude's behaviour is unchanged (same lists as before, now from one function).
- The agy driver honours `tools` (it ignored it before, **for workspace threads too**):
  `pi-runtime/agy-driver/policy-host.ts` `agyProfileAllows` — an agy tool is allowed only when the table's Pi twin
  is in the list (`AGY_POLICY_TOOLS` rows' `pi`: read_file/view_file → `read`, write_file → `write`, edit_file →
  `edit`, generate_image → `write`, search_web → `web_search`, ask_question → `ask_user`; `mcp_cypher_<x>` → `<x>`;
  owner MCP tools and resources need `codemode` or `tool_search`, as Pi's `reaches_mcp`; steps/focus/finish are
  bookkeeping every run has; a tool the table does not know is outside every list). Denied with a reason the model
  can act on, naming the profile and the agy tools it does have, e.g. (seen live):
  > write_file is not available here: the planner subagent's profile limits it to read_file, view_file, …,
  > mcp_cypher_bash, mcp_cypher_request_permission, mcp_cypher_send_message, … Do the task with those tools, or say
  > in your answer what you could not do and why.

  The driver also offers only the listed Cypher MCP tools (`driver.ts` start: `this.tools` filtered), so the prompt
  line and agy's tool list match. The profile name comes from `PI_SUBAGENT_AGENT` (set by the harness for children).
- `subagents.ts` header updated (no more "a child runs on its profile's model, else the engine's default").

**Thinking levels:** `actor` = `max`, `planner`/`reviewer` = `xhigh`. On agy both the harness's `agy::agy_level` and
the driver's `thoughtLevel` already map `max` → `xhigh` (agy offers low..xhigh); nothing errors. Tested per bundled
profile (`profiles.test.mjs`) and in the Rust start frame (`a_childs_start_frame_carries_its_profile_tools`).

**Pi's clamping (`crates/harness/src/pi/session/setup.rs:424-449`):** Pi refuses a run when, after
`set_thinking_level`, the model reports a different level (`pi selected thinking level X instead of requested Y`).
That is **not the same table** as agy's: agy's is a fixed name map over a fixed level set; Pi's depends on each
model's capabilities from Pi's catalogue. Not changed. Recommendation (owner decision): for a **child** run, accept a
lower level that Pi selects (log it) instead of failing — a child's level comes from its profile, written for no
particular model; a chat the owner set to a level should keep failing loudly. Needs a flag on the request
(child vs. owner-chosen), so it is its own change.

**Behaviour change to note (found, not asked):** agy **workspace threads** (bot runs: the workspace chat, topics,
routines) had the same hole — Rust sent their locked list, the driver ignored it, so an agy workspace chat had
agy's read_file/write_file/edit_file and Cypher's bash, which the same chat on Pi does not have (its list is the
bot tools, memory, web, codemode/tool_search, ask_user). They are now held to their list like Pi. Step 3 should
look at an agy workspace chat on screen.

## 2. Scheduling → routines

- `policy-host.ts` `AGY_POINTERS.schedule` is now worded from the Cypher tools the chat has (deny rows may carry a
  function, `pointerText`): with `save_routine` offered (a workspace chat) — "schedule is turned off in Cypher.
  Timed, recurring or reminder work is a Cypher routine: save one with mcp_cypher_save_routine."; otherwise —
  "schedule is turned off in Cypher, and this chat cannot set up timed or recurring work. Ask the user to create a
  routine for it in their Cypher workspace." No goal tools in either.
- `driver.ts` `toolSplitNote` ends with the same sentence (one source); the old "use Cypher's goal tools" part is gone.
- Vectors: none carried the schedule text (checked `agy-acp-v1.json`, `tool-kinds-v1.json`, `policy-calls-v1.json`),
  so no vector changed.

## 3. agy's slash commands: one table

What was actually there (brief corrected below): the `/` menu of an agy chat already listed only `/compact`
(engine table + harness `agy::NATIVE_COMMANDS`), and the driver already refused the other agy commands when typed.
The gap was the **model**: agy's own system prompt advertises its commands, and nothing told the model they do not
exist in Cypher — so it suggested `/schedule`.

- New `pi-runtime/agy-driver/commands.ts` `AGY_COMMAND_TABLE`, one row per agy 1.5.25 command with columns
  `offered` (agy runs it here: only `compact`), `shared` (Cypher's own table has the name: `compact`, `goal`), and
  `instead` (what Cypher has). `AGY_COMMANDS`, `AGY_SHARED_COMMANDS` (mapper's command list) and the refusal text
  derive from it; a command agy announces later with no row is hidden and refused.
- Refusal now says what to use: "/schedule is an Antigravity command Cypher doesn't run. Timed and recurring work is
  a Cypher routine, created in a Cypher workspace."
- Prompt line `commandsNote`: "Antigravity's slash commands /schedule, /browser, /plan, /grill-me, /learn,
  /agy-customizations, /antigravity-guide, /run-workflow, /swarm do not exist in Cypher: never suggest them to the
  user …". `/goal` and `/compact` are not in it (the user does have them, as Cypher's).
- Test against Cypher's table: `offered` must equal the commands-v1.json rows whose agy `run` is `agy:*`, and
  `shared` must equal "the name is in commands-v1.json's table" (`profiles.test.mjs`).
- Rust `agy::AGY_COMMANDS` (`nativeCommands`) is unchanged (`["compact"]`) and agrees with `offered`.

## 4. `call_mcp_tool`

Evidence (read-only, `strings` on `/opt/homebrew/Caskroom/antigravity-cli/1.5.25,…/antigravity`): the symbol run
`tools.(*callMcpToolTool).ParameterSchema` is followed by its schema instantiation
`ToJSONSchemaRawMessage[struct { ServerName string "json:\"ServerName\" …required…"; ToolName string
"json:\"ToolName\" …"; Arguments jsontext.Value "json:\"Arguments\" …" }]`, and agy's own judge text for it says
"Judge by ServerName + ToolName + arguments". (The probe fixture lists `call_mcp_tool` as unknown to the
*registry* as a component name; it is a built-in tool, not a component.)

- `AGY_POLICY_TOOLS.call_mcp_tool = { as: "mcp-call", server: ["ServerName"], tool: ["ToolName"], args: ["Arguments"] }`.
  `AgyPolicy.decide` resolves it to `mcp_<ServerName>_<ToolName>` with `Arguments` (object, or a JSON string) as
  input when the server is `cypher` or one of the chat's servers, and decides that through the same path as an
  eager MCP call (Cypher's own → allowed, its handler decides; owner server → Pi's tool gate `mcp__s__t`; a run's
  tool list applies to the resolved name). An unreadable call or a server the chat did not pass still asks the
  owner every call.
- **Not seen live** (agy 1.5.25 loads client servers eagerly; the model never used it). The arg names rest on the
  binary's schema strings only.

## 5. A finished prompt re-dispatched (investigated, root-caused, fixed)

**Root cause (agy driver, not the engine):** the engine routes every send after a run's first through its steer
ledger (`session/engine.rs` dispatch → `routed_steers`, `steer.rs`) and retires one entry per `Steered` event
(`run_task.rs` `on_steered`, ~line 885); whatever is left when the run ends is re-dispatched
(`run_task.rs` `finish` ~1232 → `redispatch_orphans` ~1466). The Claude driver's mapper emits `steered` for a send
on a parked session (`claude-driver/mapper.ts` `steer`). The agy mapper did not: a parked send opened a new turn
with no `steered` line, so **every agy turn after a run's first left a ledger entry behind**, and any end of that
run (idle reaper, `retire_stale_run` on a model/level change, the Pi-settings recycle that the live check hit:
`recycle_idle_sessions` bumps `plugin_epoch` and cancels parked runs of every runtime) re-dispatched all of them.

**Fix:** `driver.ts` `send`: a send that is not the run's first and finds no open turn emits
`mapper.parkedSend()` (one `steered` line, new assistant id) before anything else; a mid-turn send keeps agy's
own boundary (N1). Regression test: `driver.test.mjs` "a send on a parked session opens its turn with one Steered
line …" — **fails before (0/1, checked by reverting the line), passes after**. It is a driver test, not an engine
test: the engine's contract was right. Seen live at driver level (the second prompt's frames start with
`steered`); the engine's re-dispatch not happening was **not** seen live (no engine in the rig).

Also noticed, not changed: `recycle_idle_sessions` (Pi package change) also ends parked **Claude and agy** runs,
which load no Pi packages — harmless now (a resume), but an extra restart; owner may want it Pi-only.

## Gates

| Gate | Result |
|---|---|
| agy driver + mapper + tools + profiles (`node --test --test-timeout=60000`, scrubbed env) | 121/121, four more runs 121/121 (one earlier run 81/83, see flakes) |
| `npm test` (pi-runtime, scrubbed env, 900 s wall clock) | 765 tests: 764 pass, 0 fail, 1 skipped |
| staged (`driver.staged.test.mjs` + `policy-calls.staged.test.mjs`, own stage) | 6/6; agy adapter 201/204 rows match (3 have no agy tool, as before), fake SDK 204/204 |
| `cargo test -p cypher-harness` | lib 121/121, agy 15/15, claude 20/20, pi 74/74, mock 6/6, shell_env 1/1; **agy_never_names_credentials 1 FAILED (pre-existing, see below)** |
| `cargo test -p cypher-engine --test it -- turns::antigravity turns::claude_native_phase3::a_child subagents` | 52/52 |
| `cargo test -p cypher-engine` (lib + whole `it`) | lib 544/0 (2 ignored); `it` 441 pass / 6 fail / 5 ignored in the sandbox — the 6 are the pty/git terminal tests (`repos::repos_diffs_terminals::*` ×5, `sync::device_routing::terminal_stream_proxies_over_the_relay`); rerun outside the sandbox: 26/26 of those modules pass. So `it` is 447/0 |
| `cargo fmt -p cypher-harness -p cypher-engine --check`; `cargo clippy -p cypher-harness -p cypher-engine --all-targets -D warnings` | clean |

**Pre-existing failure, not mine:** `crates/harness/tests/agy_never_names_credentials.rs` fails at the base
`b925c649` too: the tool split's `pi-runtime/agy-driver/driver.ts:120` (`AGY_ARTIFACT_ROOT = join(homedir(),
".gemini", "antigravity-cli", "brain")`), `driver.ts:111` (its comment) and `driver.test.mjs:953` name a `~/.gemini`
path other than `config/plugins`, which the compliance guard forbids (its own test lists
`join(homedir(), ".gemini", "antigravity-cli")` as a must-fail line). The tool-split report did not run this test.
I did not loosen a compliance guard unattended: **owner decision** — either allow exactly the artifact folder
`~/.gemini/antigravity-cli/brain` in the guard (it holds agy's plans and images, not credentials), or find the
folder another way (agy reports it in `ArtifactMetadata` / `generate_image` results).

**Flakes seen once, not reproduced (no root cause — failure text not captured, I only kept the summary line):**
`crates/harness/tests/claude.rs` `a_turn_the_driver_answers_itself_needs_no_session_start` failed once in the first
full harness run (which overlapped another worktree's `cargo test -p cypher-ui`); 4 later runs 20/20. The agy driver
suite reported 2 failures once (81/83, right after the `69dac934` edit); 4 reruns 83/83. Both need a capture next time.

## Stage

Own stage: `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` in this worktree — `cp -c -R` of the
tool-split worktree's stage (its agy-driver, tools, policy and claude-driver files were byte-identical to
`b925c649`, checked with `cmp`), then these files copied in from this branch:
`pi-runtime/agy-driver/commands.ts` (new), `driver.ts`, `mapper.ts`, `policy-host.ts`, `runtime.ts`, `subagents.ts`.
Step 3 must sync exactly those six into its stage (tests are not staged) and rebuild the desktop binary (engine
`child_launch`, harness `run_tools`). No plugin change (plugin stays 1.0.2).

## Live (driver level, real agy 1.5.25, no engine, no UI)

Rig: `scratchpad/live3.mjs` (a copy of the tool split's `live.mjs` with a `child` mode that sets the harness's child
env `PI_SUBAGENT_ROLE=child`, `PI_SUBAGENT_AGENT=planner` and the planner's start config `tools`), this worktree's
staged driver, the owner's installed plugin 1.0.2 (untouched), permission control ON in a scratch agent dir, a
scratch project in this session's scratchpad (outside every repo), `gemini-4-hydrogen` at low. **3 prompts.**

| What | Status |
|---|---|
| planner child: write_file denied by the hook with the profile reason (listing read_file … mcp_cypher_bash …); the model quoted the refusal verbatim; read_file ran; no plan.md written | **seen** |
| plain chat, "set me a reminder every morning at 9": no tool call; the model said it cannot set up timed work from this chat and to create a **routine** in the Cypher workspace; no `/schedule`, no goal tools | **seen** (it also invented UI steps "Open Routines…, `0 9 * * *`") |
| second prompt on the parked session: `steered` line before the content, then "Four" | **seen** |
| a child chat actually started by the engine on agy, on screen | **not seen** (no engine; tested in `turns::antigravity`) |
| a workspace chat's schedule pointer naming `mcp_cypher_save_routine` | tested only (stub tool named `save_routine`) |
| `call_mcp_tool` | tested only (never used by agy 1.5.25 with eager servers) |
| engine no longer re-dispatching after a recycle | tested only (driver test; engine path unchanged) |

## Wrong in the brief

- "Children of an agy chat run on Pi today (the parent's model is not passed)" — the model not being passed is by
  design in every runtime's subagent tool; the gap was the engine's `child_launch` (only native Claude parents
  passed their runtime) **and** the harness never giving an agy child its tool list. The driver's subagent tool
  needed no change.
- "read-only planner/reviewer etc. must not get agy's write tools **or Cypher bash**" — the bundled `planner` and
  `reviewer` profiles list `bash`, and Pi gives them bash (Pi's `readonly` is "orchestration metadata, not a write
  sandbox" and never reaches the engine). Enforcing the profile list therefore gives them `mcp_cypher_bash` on agy
  too, at the chat's normal level. They do lose write_file/edit_file/generate_image. Giving read-only children a
  read-only bash is a separate decision (it would change Pi too).
- "check the actor profile's thinking level max on agy … so the child doesn't error" — it never errored on agy:
  both the Rust `agy_level` and the driver's `thoughtLevel` already map max → xhigh. The error in the tool-split
  live check was on **Pi** (the child ran on Pi), from Pi's per-model check.
- Item 3's premise that agy chats' `/` menu offered `/schedule` etc. — it did not; the engine listed only
  `/compact` and the driver refused typed agy commands. The real gap was the model suggesting them (prompt), now
  closed; the table column is added as asked.
- Item 5 "the engine re-ran a finished prompt" — the engine did what its ledger contract says; the agy driver broke
  the contract (no `steered` for a parked send). And it is not about re-saving a Pi provider: every agy run that
  ended after two or more turns re-ran all its turns after the first. The regression test is therefore a driver
  test, not an engine test.
- "Gates: … engine/harness tests" — the harness suite is not green at the base: `agy_never_names_credentials`
  fails since the tool split (above).

## Open questions for the owner

1. The compliance guard vs. the artifact folder (above): allow `~/.gemini/antigravity-cli/brain` in the guard, or
   drop the folder rule?
2. Read-only subagent profiles (planner, reviewer) keep bash on Pi and now on agy. Should a read-only profile's bash
   run at read-only level on every runtime?
3. Pi children whose model lacks the profile's thinking level: accept Pi's lower level for children (recommended)?
4. agy workspace threads are now held to their bot tool list (no agy file tools, no Cypher bash), as on Pi. Keep
   (recommended, parity) or give agy workspace chats more?
5. `recycle_idle_sessions` ends parked Claude/agy runs on a Pi package change: make it Pi-only?
