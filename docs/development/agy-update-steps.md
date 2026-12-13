# Antigravity `update_steps` → Cypher's live plan

Owner's request "帮我接上" (2026-12-11): agy's built-in `update_steps` tool should show as the live
plan/checklist exactly as Claude's `TodoWrite` does, on desktop and iOS. Branch
`cypher/agy-update-steps` (from `cypher/antigravity-fixes` @ `4d826ae7`), commit only.

## 1. The real shape (recorded, not guessed)

**Binary strings** (agy 1.5.25, `third_party/jetski/cortex/core/tools/update_steps.go`):

- args `{steps: [{title, status}]}`; `steps` is `required, maxItems=12`, "The full ordered list of
  steps (at most 12). Replaces any previous list."
- `title`: required, "Short imperative title of the step (2-6 words)".
- `status`: required, `enum=pending, in_progress, done, skipped, failed`.
- agy's own prompt for it: call it for 3–12 steps; always send the full list; mark the current step
  `in_progress`; "When the last step is finished, call it once more with every step done".
  A sibling tool `update_focus` ("the finer-grained activity inside a step") exists too (see §10).

**Live probe** (one prompt, free `gemini-4-hydrogen-low`, `agy acp --sandbox`, a 4-step task where
step 3 had to be skipped; scratch script, not committed). Fixture:
`protocol/vectors/agy-update-steps-v1.json` (the 8 update_steps frames in arrival order, the count
of every `session/update` kind in the prompt, the schema, and the expected driver lines).

- Each `update_steps` call is a `tool_call` (`status: in_progress`, `kind: "other"`,
  `title: "Run update_steps"`, `args` = `rawInput` = the full list), then **one**
  `tool_call_update` `completed` ~15–30 ms later with **no `rawOutput` and no `content`**.
- Four calls: [in_progress, pending×3] → [done, in_progress, pending×2] → [done, done, **skipped**,
  in_progress] → [done, done, skipped, done]. Every call has its own `toolCallId`.
- **No ACP `sessionUpdate: "plan"` at all** (update kinds in the prompt: agent_message_chunk 1,
  available_commands_update 3, config_option_update 2, session_info_update 1, tool_call 7,
  tool_call_update 13, usage_update 6).
- **No `session/request_permission` for update_steps** under agy's default mode (the three requests
  were for `write_file`).

## 2. Mapping

| agy | Cypher (driver line) |
|---|---|
| first `tool_call` of `update_steps` | `toolCall {id: "acp-plan" (LIVE_PLAN_TOOL_ID), call: {kind: "todo", items}}` — the same singleton row TodoWrite uses; the engine refreshes it in place |
| its `tool_call_update` (completed or failed) | `toolResult {id: "acp-plan", isError: <failed>, output: null}`: no output row, it only resolves the plan row (see §6, "the spinner") |
| ACP `plan` update | nothing (see §4) |

Table-driven, no per-capture branches:

- `pi-runtime/agy-driver/tool-kinds.ts`: `AGY_PLAN_TOOLS` (`update_steps: {list: "steps", text:
  "title", status: "status"}`) and `AGY_STEP_STATUS`; `agyToolRow(id, name, args)` returns the row
  id (LIVE_PLAN_TOOL_ID for a plan tool) with the ToolCall.
- `pi-runtime/agy-driver/mapper.ts`: shows the row under that id; a plan call's result becomes a
  result for that id with no output (`planCalls`).
- `crates/harness/src/agy/wire.rs`: the Rust half of the same table (`AGY_PLAN_TOOLS`,
  `AGY_STEP_STATUS` in `agy_typed_call`), held to the vector by cypher-harness `tool_kinds_vectors`.
- `pi-runtime/agy-driver/policy-host.ts`: `update_steps: {as: "allow"}` (see §5).

## 3. Statuses → `TodoItem {text, done}`

`TodoItem` has only `text` and `done`, so:

| agy status | `done` | `text` |
|---|---|---|
| `done` | true | title |
| `pending` | false | title |
| `in_progress` | false | title (TodoWrite's `in_progress` is not shown either) |
| `skipped` | false | `title (skipped)` |
| `failed` | false | `title (failed)` |
| anything else / missing | false | `title (<status, _ → space>)` / title |

Why: `done` is the only finished state, as TodoWrite's `completed`; agy itself counts skipped and
failed apart from done ("N/M steps, plus any skipped or failed count"), so a skipped step must not
read as done. Keeping the status in the text means nothing agy says is silently lost without a proto
change. **What TodoItem cannot express:** which step is in progress, and skipped/failed as states
(they are only words in the text, so the chip's "N/M done" counts them as open). Showing them as
real states would need a `status` field on `TodoItem` and rendering on both clients; not done here.

## 4. One plan source: the tool

agy 1.5.25 sends no ACP `plan` update (recorded), so the tool is the only source. The mapper keeps
dropping `plan` (comment + test), so if a later agy started sending both, the plan still shows once.
Why the tool rather than `plan`: it is what agy really sends; it carries agy's own statuses
(`skipped`/`failed`, which ACP's plan entries cannot), and it goes through the same path as Claude's
TodoWrite (LIVE_PLAN_TOOL_ID), so the engine and both clients need no change.

## 5. Permissions

Before this change `update_steps` was not in `AGY_POLICY_TOOLS`, so the policy treated it as "an
Antigravity tool Cypher has no rule for" and **asked the owner on every call** (checked: with the row
removed, the new driver test gets `deny, deny` from the auto-Deny answerer instead of
`auto_approve`). Now it is `{as: "allow"}`, like Claude's `TodoWrite` (`claude-host.ts`
`if (name === "TodoWrite") return { ok: true }`), so the hook answers `auto_approve` on every level
(read-only included) and the gate's layer 4 sees it as allowed. `policy-calls-v1.json` has no
TodoWrite or bookkeeping row (its cases are the audit replay's), so the pin is the `policy: "allow"`
column of `agy-acp-v1.json` `toolKinds` plus a mapper test that every `AGY_PLAN_TOOLS` tool is an
`allow` row. `fake-agy.mjs` now runs update_steps unasked under agy's own policy and completes it
with no output, as recorded.

## 6. The spinner: where I departed from "drop the results like TodoWrite"

First version dropped the results, as the brief said and as Claude's driver does for TodoWrite
(`claude-driver/mapper.ts` `todoIds`). Live, the plan row then **kept spinning after the turn had
ended** (`s5-group-open.png`, `s7-plan-detail.png`): nothing ever resolves `acp-plan`. The doc fold
(`crates/doc/src/parts.rs`, `AgentEvent::ToolCall`) replaces an existing row's call but keeps its
`resolved`, and the mock harness's live plan (`crates/harness/src/mock/progress.rs`) sends
`ToolResult {id: acp-plan, output: None}` right after each plan update. So agy now does the same:
each completed/failed `update_steps` sends a result with **no output** for `acp-plan`. Live after the
change: the row shows ✓ (`s9-group-open.png`). A failed update would mark the row failed until the
next successful one.

**By the code, Claude's TodoWrite has the same stuck spinner** (it drops the result too). I did not
see it on a Claude chat and did not change the Claude driver (other runtime, its vectors pin "no
result"). Owner decision: apply the same one-line change to `claude-driver/mapper.ts`.

## 7. Commits

| sha | subject |
|---|---|
| `1998135c` | Antigravity: update_steps is the live plan (acp-plan todo, no result row, allowed unasked) |
| `4c377eb2` | Antigravity: an update_steps result resolves the plan row (no output), so it stops spinning |
| (this file) | Antigravity update_steps: report |

## 8. Tests

All on this branch, `CYPHER_*`/`PI_*` scrubbed for node suites, node 24.19.0.

| suite | result | on |
|---|---|---|
| `agy-driver/mapper.test.mjs` + `driver.test.mjs` (`--test-timeout=120000`) | **102/102** | `4c377eb2` (also 102/102 at `1998135c`) |
| `agy-driver/driver.staged.test.mjs` against my stage | **2/2** | stage with `1998135c`'s driver files |
| `npm test` in `pi-runtime` (all node suites incl. agy) | **746 run, 745 pass, 0 fail, 1 skipped** | `1998135c` (ran without `--test-timeout`: npm's own script; see §10) |
| cypher-harness `tool_kinds_vectors` (Rust half of the table) | **1/1** | final vectors |
| cypher-ui `tool_kinds_chip_vectors` + `_agy` | **2/2** | final vectors |
| iOS `ToolKindsChipTests` (own simulator) | **3/3** (first run 2/3, see §10) | final vectors |
| `cargo fmt --all --check` | clean | |
| `cargo clippy -p cypher-harness --all-targets -D warnings` | clean | |
| negative check: `update_steps` row removed from `AGY_POLICY_TOOLS` | new driver tests fail (`deny, deny` vs `auto_approve`) | restored |

Not run: cypher-ui / engine / proto full suites, iOS full CypherTests (only Rust in `cypher-harness`
changed; the engine and both clients were not touched).

## 9. Live check (own instance `agy-steps`, desktop)

Instance `agy-steps` from this worktree's `target/debug/cypher` (`development,dev-capture`),
`CYPHER_HARNESS=pi`, `CYPHER_PI_RUNTIME_DIR` = an APFS clone of the fixes branch's verified package
(`cypher-pi-runtime-1.5.2.8-macos-arm64`, its agy-driver identical to `4d826ae7`, checked with
`cmp`) with my three driver files copied over, permission control ON (every approval `ask`),
agy enabled (plugin 1.0.2 connected, signed in, "Antigravity Starter Quota"). Project and chats
created with `rpc_probe Mutate`; prompts typed through dev-capture. Screenshots in
`/Users/administrator/.cypher-development/local-ui-agy-steps/capture/`:

| shot | what it shows | status |
|---|---|---|
| `s3-live-1.png`, `s3-live-3.png` | chat 1 mid-run: the group reads "Edited 1 file · updated todos" while agy works | **seen** (row collapsed) |
| `s4-done.png`, `s5-group-open.png` | chat 1 done: ONE `Todo 3/3 done` row (four update_steps calls folded into it), no tool row named update_steps, **no permission card** at any point | **seen**; the row spins (old code, §6) |
| `s7-plan-detail.png` | its checklist: `[x] Create alpha.txt` / `beta` / `gamma` | **seen** |
| `s9-group-open.png` | chat 2 (new driver with the §6 fix): `Todo 2/3 done` with ✓ | **seen** |
| `s10-plan-skipped.png` | its checklist: `[x] Create delta.txt containing d`, `[ ] Skip step two (skipped)`, `[x] Create omega.txt containing o` | **seen** |

Not captured: an expanded plan row *while* it updates (the turns took 12–17 s and the group is
collapsed by default; the refresh in place is tested, and the final rows show the folded result).
iOS live: **not done** (only the chip tests); iOS renders the same `todo` part.

## 10. What I did not check, and facts in the brief that did not hold

- **"Drop its tool results like TodoWrite" leaves the plan spinning forever** (§6). I changed agy to
  the mock harness's pattern instead, and Claude very likely has the same defect (read, not seen).
- **The two clients' `todo` chip text differs, and that is why TodoWrite's vector row names no
  `chip`.** Desktop: "Todo · 1/3 done" (`tool_chip_content`); iOS: "Todo · task list"
  (`ToolChipContent.swift`, reads a `summary` field the doc does not carry). My first rows named the
  desktop chip and the iOS test failed (2/3); I removed `chip` from the rows, as for TodoWrite.
  Pre-existing; not fixed here.
- **"policy-calls-v1.json agy column" is not where TodoWrite's treatment lives**: that vector holds
  the audit replay's cases, none for TodoWrite. The Claude rule is a name check in
  `claude-host.ts`; the agy rule is the `AGY_POLICY_TOOLS` row, pinned by the `toolKinds` `policy`
  column and tests.
- **The earlier report's "tool-kinds-v1.json lacks agy rows"** is half true: it has 11 agy rows (13
  now), but still none for the R4 tools (only in `agy-acp-v1.json`).
- **This worktree had no `pi-runtime/node_modules`**, so `driver.test.mjs`'s N5 test failed
  (`@earendil-works/pi-coding-agent` not found) until I ran `npm ci` (install scripts not run).
- **`npm test` has no `--test-timeout`**: I first started `npm test` as is; I could not stop it from
  the sandbox (it had re-parented), so it ran to the end (746/745/0/1 skipped). The agy suites were
  also run separately with `--test-timeout=120000`.
- **`~/.cypher-development` is not writable from the sandbox**, so `dev-instance.sh start` fails at
  `mkdir` there; every instance command (start, capture/drive, stop) needed a one-line escalation
  (approved by the reviewer, no owner wait).
- **`update_focus`** (agy's sibling "what I'm doing now" tool) is still unknown to Cypher: it would
  show as a generic tool and **ask the owner on every call**. agy did not call it in my three
  prompts. Not changed (no recorded shape).
- **Not represented:** which step is `in_progress`, and skipped/failed as real states (§3).

## 11. Leftovers

- Dev instance `agy-steps`: **stopped** (`dev-instance.sh stop all` by name; no driver/agy process of
  mine left). Data kept: `~/.cypher-development/local-engine-agy-steps`,
  `~/.cypher-development/local-ui-agy-steps` (two agy chats "Create Three Text Files" and "Three Step
  File Creation Ta…", project `live-project` in my scratchpad).
- Simulator `agy-steps-ios` (0CD4A83A): **deleted**.
- In the worktree (untracked/ignored): `target/` (debug build, `target/ios-unit-tests-steps`),
  `pi-runtime/node_modules`.
- In my scratchpad (goes with it): the probe script and its wire log, the ~615 MB stage clone, the
  live project.
- Owner's agy: three new agy conversations (probe + two live chats); undo with `agy conversations
  clean`. Plugin untouched (1.0.2).
- `agy-desktop` and the fixes worktree: not touched (read the package only).
