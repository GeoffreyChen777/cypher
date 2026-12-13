# Cypher-level commands: one command table for every runtime

Status: design (2026-11-28, step 1 of the plan "Cypher-level commands"), on
`cypher/runtime-refactor-commands` from `cypher/runtime-refactor` @ `6a03a72f`. Step 2 (§2, the
command table and both clients) is built: see [§8](#8-step-2-notes-2026-11-28). Step 3 (§3,
`/goal` in the engine, pi-goal dropped) is built: see [§9](#9-step-3-notes-2026-11-28). Step 4
(§4 `ask_user` as one Cypher tool, pi-ask-user dropped; §5 custom commands) is built: see
[§10](#10-step-4-notes-2026-11-28). Step 5 (prompt blocks, codemode and `/explain` on Claude,
every gate from clean; then the live checklist) is done: see [§11](#11-step-5-notes-2026-11-28)
and [§12](#12-step-5-part-b-notes-2026-11-28). Companion to [runtimes.md](runtimes.md) (the native Claude runtime, §6 Cypher tools,
§7 prompt addendum, §15.x delivery notes).

Owner's words: "斜线命令列表，比如 /compact，应该对任何运行时都统一吧。不然我用不同的模型，会需要记住不同的命令。"
and "像 goal 应该是cypher通用的命令".

**Governing principle.** A feature lives in the layer that owns its state and its trigger.
Cypher features — commands, UI, anything synced or visible on iOS — live in the engine, or in
the shared capability layer (`pi-runtime/tools/`, `pi-runtime/features/`, `pi-runtime/policy/`)
registered by both adapters. How a model or provider talks and manages its context stays in
runtime plugins (Pi packages, the Claude driver).

Source read for this doc: the repository at `6a03a72f`, and — because the worktree has no
`pi-runtime/node_modules` — the packaged Runtime of refactor step 5
(`~/.cypher-development/runtime-refactor/package-final/cypher-pi-runtime-1.5.2.6-macos-arm64.tar.gz`,
unpacked under `target/commands-scratch/`). Citations into a package read
`<package>/src/<file>:<line>`, e.g. `pi-goal src/lifecycle.ts:519`.

## 1. Ownership

### 1.1 Every remaining feature

| Feature | Today's home | Target layer | Why | Step |
| --- | --- | --- | --- | --- |
| `/goal` + `goal_complete`/`goal_blocked`/`goal_wait` | `@narumitw/pi-goal` 0.55.0 (Pi only; state in Pi session entries `goal-state`) | engine (`crates/engine/src/goal/`), tools in `pi-runtime/tools/goal.ts` | Cypher command; state must sync, show on iOS, survive a runtime switch; a plan sets it | 3 |
| `ask_user` | `pi-ask-user` 0.17.2 on Pi; the driver's port (`pi-runtime/claude-driver/ask-user.ts` + flow in `pi-runtime/tools/ask-user.ts`) on Claude | one tool in `pi-runtime/tools/ask-user.ts`, both adapters; UI/answers stay engine-owned (`InputRequested`/`InputResolved`) | one definition, two registrations today | 4 |
| Command list (`ListCommands`) | per harness: Pi's `get_commands` + synthesized built-ins (`crates/harness/src/pi/discovery.rs:13`), `NATIVE_COMMANDS` (`crates/harness/src/claude.rs:63`); clients hard-code choices/groups/icons (`crates/ui/src/composer/slash_menu.rs:116`, `crates/ui/src/prefs/slash_commands.rs:142`, `apps/ios/Cypher/Composer/SlashCommands.swift:314`) | engine table `crates/engine/src/commands/table.rs`, vector `protocol/vectors/commands-v1.json` | one list for every runtime | 2 |
| Custom commands | none (Pi prompt templates and skills are per-device Pi files) | engine + registry kind `customCommands` | Cypher feature, syncs | 4 |
| File references block | `pi-runtime/extensions/cypher-file-references.ts` (Pi only, §1.2) | shared prompt blocks, both runtimes | Cypher renders the chips | 5 |
| Chat-rendering block | `crates/harness/src/pi/chat-rendering.ts` (Pi only, §1.2) | same | same | 5 |
| Context files (`AGENTS.md`/`CLAUDE.md`) | Pi + `pi-runtime/patches/pi-coding-agent-cwd-context-files.mjs`; **none on Claude** (§1.2) | driver passes Pi's rule | runtimes.md §7 item 3 promises it | 5 |
| `/explain` | `crates/harness/src/pi/explain.ts` (Pi only, state in Pi entry `cypher-explain.state`) | class 1: state in the engine, block via shared prompt blocks | Cypher command; Claude chats lack it | 5 |
| `/scripts` + `codemode` | Pi's built-in codemode (`@earendil-works/pi-coding-agent dist/extensions/codemode/`) + `pi-runtime/extensions/cypher-codemode.ts`; **none on Claude** | `codemode` as a Cypher tool on Claude over `@earendil-works/pi-codemode` (no Pi dependency); `/scripts` class 1 | the switch is a Cypher command | 5 |
| `/fast` | Pi: `cypher-fast-mode.ts` command; Claude: client action → `SetChatFastMode` (`crates/ui/src/composer/slash_menu.rs:141`) | class 1: engine → `Harness::set_fast_mode` on both | one command, shared module already | 2 |
| `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry` | shared `SUBAGENT_COMMANDS` (`pi-runtime/tools/subagent.ts`), both adapters answer (§15.16) | stays shared; listed by the engine table | already uniform | 2 (listing) |
| `/subagent-config` | Pi only (`pi-runtime/extensions/cypher-subagents.ts:130`, opens a picker) | class 1, Pi; class 3 on Claude | settings picker on Pi's `ctx.ui` | 2 |
| `/permissions` | client action, Pi chats only (`crates/ui/src/composer/slash.rs:162`) | class 1 (engine applies `/permissions <level>`), both runtimes | the policy is shared; native chats have levels | 2 |
| `/memory` | desktop client action | class 1, client-run (desktop); greyed on iOS | opens a desktop page | 2 |
| `/provider`, `/login`, `/logout` | `pi-runtime/extensions/cypher-provider-auth.ts:69-103`; desktop intercepts (`crates/ui/src/prefs/slash_commands.rs:206`) | class 1, client-run, desktop only (as today, Settings shortcuts) | they open Settings | 2 |
| `/perm`, `/perm-grants`, `/perm-root`, `/perm-log` | `pi-runtime/extensions/cypher-permissions.ts:300-350` | stay Pi-private (hidden) | diagnostics; Settings → Permissions covers grants | — |
| `/compact` | Pi `compact` RPC (`crates/harness/src/pi/session/setup.rs:60`); CC's `/compact` via streamInput (§15.12) | class 2 | each runtime compacts its own context | 2 (listing) |
| `/export-html` | Pi built-in, synthesized (`discovery.rs:20`) | class 2 on Pi, class 3 on Claude | Pi's session HTML | 2 |
| Web search | Pi: `pi-web-search` 1.7.0 tools `web_search`, `url_context`; Claude: CC built-ins `WebSearch`, `WebFetch` (`pi-runtime/claude-driver/driver.ts:36`) | stays per runtime; one Cypher name (§1.3) | provider-side implementations | — |
| `@lll9p/pi-better-compaction` | Pi package (hooks `session_before_compact`, `before_provider_request`) | stays in Pi | Pi's context management | — |
| `pi-provider-newapi` (+ `/newapi-*`) | Pi package | stays in Pi (commands Pi-private, Settings shortcuts) | provider | — |
| `@buyong/pi-devin` (+ `/devin`, `/devin-fusion`) | Pi package, on at sign-in | stays in Pi (commands Pi-private) | provider | — |
| `pi-codex-tools` (`apply_patch`, `codex_files`) + patch `pi-codex-tools-permissions.mjs` | Pi package | stays in Pi | GPT models' own edit tool | — |
| Pi built-in `mcp` / `llama` commands | `@earendil-works/pi-coding-agent` built-in extensions | stay Pi-private (Settings shortcuts) | Settings → MCP covers them | — |
| `cypher-translation.ts`, `cypher-fast-mode.ts` | Pi adapters of `pi-runtime/features/{translation,fast-mode}.ts`; driver adapters `claude-driver/{translation,fast-mode}.ts` | already shared | — | — |
| `cypher-permissions.ts` + `pi-runtime/policy/` + `@landstrip/landstrip` | shared policy, Pi adapter + driver host (`policy/host.ts`) | already shared | — | — |
| `cypher-subagents.ts` | Pi adapter of `pi-runtime/tools/subagent*.ts` | already shared | — | — |
| `cypher-provider-auth.ts` | Pi extension (Pi's auth store) | stays in Pi (auth is Pi's provider store) | provider credentials | — |
| App-shipped `bot-tools.ts`, `memory.ts`, `engine-client.mjs` | `crates/harness/src/pi/`, loaded by both runtimes (bot/memory descriptors via `botToolsModule`/`memoryToolsModule`) | already shared | — | — |
| Patches `pi-ai-response-model.mjs`, `pi-coding-agent-grep-spawn-hook.mjs` | Pi | stay in Pi | Pi internals | — |

### 1.2 Audit: do native Claude chats get codemode and file references?

**No, neither — and three more §7 blocks are missing too.** Proof:

- The Pi side loads them as Pi extensions only. `CYPHER_EXTENSIONS` (`crates/engine/src/pi/runtime.rs:751-760`)
  lists `cypher-codemode.ts` and `cypher-file-references.ts`; it is written into Pi's
  `settings.json` by `initialize_agent` (`runtime.rs:763`), which only Pi reads. The file
  references block is injected in Pi's `before_agent_start`
  (`pi-runtime/extensions/cypher-file-references.ts:40-45`). Chat rendering and `/explain` are
  app files loaded into Pi with `-e` (`crates/harness/src/pi/spawn.rs:232-236`, `:253-255`, `:490-491`).
- The Claude system prompt is built in one line, `driver.ts:404`:
  `append = [config.appendSystemPrompt, server.addendum, promptSection]` → `systemPrompt: {preset:
  "claude_code", append}` (`driver.ts:415`). `config.appendSystemPrompt` comes from Rust
  `start_config` (`crates/harness/src/claude/spawn.rs:272-274`) =
  `RunHostContext::appended_prompt_with_owner` (`crates/harness/src/lib.rs:124-142`): profile
  prompt or `APPEND_SYSTEM.md`, then the memory section — nothing else. `server.addendum` is
  only the Cypher tools' prompt notes (`pi-runtime/tools/sdk.ts:136-147`); `promptSection` is
  only the subagent delegation section (`claude-driver/runtime.ts:139`). No
  `<file_references>`, no `<cypher_rendering>`, no `<cypher_explain>`.
- Context files: the driver runs CC with `settingSources: []` (`driver.ts:411`), under which CC
  loads no `CLAUDE.md`/`AGENTS.md`, and nothing in `claude-driver/*.ts` or `crates/harness/src/claude*`
  reads them (`grep -i 'AGENTS.md\|context.files'` finds nothing). [runtimes.md](runtimes.md)
  §7 items 1, 3 and 6 describe an `append` that was never built.
- Codemode: the Claude tool list is `BUILTIN_TOOLS` (`driver.ts:36`: Read, Glob, WebSearch,
  WebFetch, TodoWrite, Artifact) plus the Cypher tools of `runtime.ts:99-108` (checked tools,
  ask_user, subagents, bot and memory tools). No `codemode`; no `/scripts` (not in
  `NATIVE_COMMANDS`, `claude.rs:63`). Owner MCP servers reach CC directly
  (`owner_mcp_servers`, `spawn.rs:74`), so the "MCP tools only codemode reaches" problem of
  `cypher-codemode.ts:12-15` does not arise there; what is missing is the batching itself.

Plan (step 5 implements):

1. **Prompt blocks, one builder.** New `pi-runtime/features/prompt-blocks.ts` exports the
   ordered Cypher blocks (`FILE_REFERENCES` moved from `cypher-file-references.ts`, which
   re-exports it). The app-shipped texts (chat rendering, explain tracking) move to plain files
   `crates/harness/src/pi/prompt/chat-rendering.txt` and `…/explain-tracking.txt`, `include_str!`'d
   by Rust and written beside the Pi extensions that read them (`spawn.rs` private support dir),
   so each text exists once. Rust's Claude `start_config` gains `cypherPrompt` (additive
   StartConfig field: chat rendering + explain block when on); the driver prepends
   `cypherPrompt`, then `FILE_REFERENCES`, then context files (Pi's rule: the cwd's
   `AGENTS.md`/`CLAUDE.md` and the agent dir's, never an ancestor's, never `CLAUDE.local.md`,
   ported from `pi-coding-agent-cwd-context-files.mjs`), then today's `append`. Order and bytes
   are fixed per chat (cache). A change after the start (`/explain on|off`) reaches the model
   as a note ahead of the next message (`DriverDeps.note`, as `/orchestrate`, §15.16), because
   SDK 0.3.321's `systemPrompt.snapshot` ignores a changed append on resume.
2. **Codemode on Claude.** `pi-runtime/tools/codemode.ts`: a Cypher tool `codemode` (Pi's
   name, description and schema taken from Pi's `extensions/codemode/tool.js`) whose handler
   runs `CodemodeSandbox` from `@earendil-works/pi-codemode` (README: "It has no pi
   dependencies") over the chat's own Cypher tool descriptors (bash, write, edit, grep, find,
   ls, bot/memory tools; `exposure: "model-only"` tools such as `ask_user` excluded, as on Pi).
   Offered on `runtimes: ["claude"]` only (Pi keeps its built-in). Every nested call goes
   through the same policy decision as a direct call: the checked tools already guard inside
   their handler (`tools/checked-tools.ts:137` `guarded(...)`), and the driver supplies the
   PreToolUse-equivalent decision for nested calls (they never pass CC's hook). CC built-ins
   (Read, Glob, WebSearch) and owner MCP tools are not script-callable on Claude (the driver
   does not run them). `/scripts on|off` becomes class 1: state in the chat's sidecar
   (`cypher-codemode.state`, Pi's entry name), read by `session_modes::read_claude`; the driver
   adds/removes `mcp__cypher__codemode` from the allowed set at the next start and tells the
   model by note.

### 1.3 Web search: two implementations, one Cypher name

- Today the model sees **`web_search` + `url_context`** on Pi (pi-web-search
  `src/index.ts:67,97`) and **`WebSearch` + `WebFetch`** on Claude (CC built-ins,
  `driver.ts:36`). Cypher already treats them as one capability: both decode to
  `ToolCall::WebSearch`/`WebFetch` (`crates/harness/src/pi/wire.rs:331`,
  `crates/harness/src/claude/wire.rs:259-262`, vector `tool-kinds-v1.json` `piTwin`), and a
  profile's `web_search`/`web_fetch` maps to CC names in one place (`claude/wire.rs:214-215`).
- Target: the **Cypher name is `web_search`** (and `web_fetch`) everywhere Cypher names tools
  — profiles (`crates/engine/src/bots/profile.rs:139`), policy, tool kinds, prompt text — and
  each runtime keeps its own implementation under its native model-facing name. Making the
  model-facing name identical would mean disabling CC's server-side `WebSearch` and serving
  `mcp__cypher__web_search` through a Claude one-off query per search (a CC process each,
  `features/claude-one-off.ts`): slower, and still not byte-identical (`mcp__cypher__` prefix).
  Open question 1.
- `url_context` (Gemini URL context, up to 20 URLs) and `WebFetch` (one URL + prompt) differ in
  shape; both stay, chip parity is already pinned by `tool-kinds-v1.json`.

## 2. The command table

### 2.1 Classes

- **Class 1 — Cypher command.** One definition and one behaviour on every runtime. Run by the
  engine (`run: "engine"`), by the shared capability layer on the engine's routing
  (`run: "shared"`, e.g. the subagent commands both adapters answer with `SUBAGENT_COMMANDS`),
  or by the client (`run: "client"`, a page it opens).
- **Class 2 — runtime command under one Cypher name.** Same name and argument everywhere; each
  runtime implements it its own way (`run: "pi:<how>"`, `run: "claude:<how>"`).
- **Class 3 — unsupported on a runtime.** Choosing it explains, sends nothing. The engine fills
  the gap where it can (that turns the row into class 1 or 2 for that runtime). Two kinds,
  one rule on every runtime (agy round 7 A18; agy round 8 for Claude): a command still to come
  (`Run::Unavailable`) is shown greyed with its reason; a command the runtime will never run
  (`Run::Absent`, another runtime's, `menu: false` in the vector) is hidden from its `/` menu
  and not found by typing — typed in full it is still answered with the reason. On Claude chats
  that hides `/export-html` and `/subagent-config`; on Antigravity chats also `/fast`.

Class is per (command, runtime): `/explain` is class 1 on Pi and class 3 on Claude until step 5.

### 2.2 The table

Names, descriptions and hints are today's exact strings unless marked *new*.

| Command | Args / choices | Class on Pi | Class on Claude | Run |
| --- | --- | --- | --- | --- |
| `/goal` | `status`, `pause`, `resume`, `clear` (alias `stop`), `edit <objective>`; else `[--tokens N] [--time D] [--replace] <objective>` | 1 | 1 | engine (built in step 3; on a host whose Runtime has no `extensions/cypher-goal.ts`, Pi → pi-goal and Claude "Needs a newer Pi Runtime") |
| `/fast` | `on`, `off` (*new*; bare toggles) | 1 | 1 | engine → `Harness::set_fast_mode` (Pi gains it) |
| `/permissions` | `ask`, `project`, `full` | 1 | 1 | engine sets the chat's level (today client-only, Pi-only) |
| `/orchestrate` | `on`, `off`, `status` | 1 | 1 | shared (`SUBAGENT_COMMANDS`) |
| `/subagents` | — | 1 | 1 | shared |
| `/subagent-status` | — | 1 | 1 | shared |
| `/subagent-retry` | task id | 1 | 1 | shared |
| `/subagent-config` | — | 1 | 3, hidden (round 8): "Subagent settings open from a Pi chat or Settings → Agents" | Pi extension picker |
| `/explain` | `on`, `off`, `status`, else focus text | 1 | 1 (step 5; class 3 before it) | the app's explain.ts on both: Pi `-e`, the Claude driver's adapter (§11) |
| `/scripts` | `on`, `off` | 1 | 1 (step 5; class 3 before it) | Pi codemode / Cypher's `codemode` tool on Claude (§11) |
| `/memory` | — | 1 (client) | 1 (client) | desktop opens memory; iOS greyed "Opens on the desktop" |
| `/compact` | custom instructions | 2: Pi `compact` RPC | 2: CC `/compact <instructions>` via streamInput | runtime |
| `/export-html` | output path | 2: Pi built-in | 3, hidden (round 8): "Export runs in Pi chats only" | runtime |
| `/provider`, `/login`, `/logout` | `add` / provider id | 1 (client, desktop) | 1 (client, desktop) | desktop opens Settings; iOS hidden (advanced, as today) |
| custom `/name` (§5) | template args | custom | custom | engine expands |

**Final lists.** Class 1: `goal`, `fast`, `permissions`, `orchestrate`, `subagents`,
`subagent-status`, `subagent-retry`, `subagent-config` (Pi), `explain` (Claude since step
5), `scripts` (Claude since step 5), `memory`, `provider`, `login`, `logout`. Class 2:
`compact`, `export-html` (Pi). Class 3 on Claude: `subagent-config`, `export-html` (and
`explain`, `scripts` until step 5). Class 3 on Pi: none. Not commands today: **translation** is a
chat/agent setting (`GetPiTranslationSettings`/`SetPiTranslationSettings`, translation
chips) and **model** is the composer's picker; no `/translate` or `/model` is added (open
question 9).

### 2.3 Runtime-private commands

Everything a runtime offers that is not in the table. Default: **hidden** from every `/` menu.

Pi (from `get_commands` of the 1.5.2.6 Runtime): `perm`, `perm-grants`, `perm-root`,
`perm-log` (cypher-permissions), `newapi-provider-add`, `newapi-provider-list`,
`newapi-provider-remove`, `newapi-generate-models-json` (pi-provider-newapi), `devin`,
`devin-fusion` (pi-devin), `mcp`, `llama` (Pi built-ins), the owner's prompt templates and
`skill:<name>` skills. Decision: hidden from the `/` menu; desktop Settings → Commands lists
them in a "Pi only" group whose toggles show them in Pi chats' menus (today's opt-in); typed
on a Pi chat they still run (today's behaviour). On Claude chats they are class 3 if typed
("`/perm` runs in Pi chats only"). Prompt templates and skills can be imported as custom
commands (§5.5).

Claude Code (`system/init.slash_commands` under the driver's `settingSources: []`, SDK
0.3.321, probe `~/.cypher-development/runtime-redesign/phase2/e7-fast/2026-11-26T15-50-25-388Z.jsonl`):
`compact` (→ class 2) and, all hidden and **never run**: `clear`, `context`, `model`, `effort`,
`fast`, `goal`, `config`, `init`, `mcp`, `agents`, `rename`, `color`, `output-style`,
`autocompact`, `focus`, `heapdump`, `import`, `reload-plugins`, `reload-skills`, `usage`,
`usage-credits`, `extra-usage`, `insights`, `recap`, `doctor`, `security-review`,
`ultrareview`, `code-review`, `simplify`, `verify`, `debug`, `batch`, `loop`, `schedule`,
`advisor`, `deep-research`, `design`, `design-sync`, `design-consent`, `design-revoke`,
`dataviz`, `update-config`, `fewer-permission-prompts`, `auto-mode-setup`, `send-to-project`,
`claude-api`, `workflow-authoring`, `workflow-launch-exec`, `__remote-workflow`, `run`,
`run-skill-generator`, `plugin-authoring`, `skill-doctor`, `list-agents`, `team-onboarding`
(`/cost` is not in this SDK's list). Why never run: they change state behind Cypher's back
(`clear` drops CC's conversation while Cypher's transcript keeps it; `model`, `effort`, `fast`
bypass the chat's config; `goal` is CC's own, which would shadow Cypher's). The guard: Rust's
start config gains `nativeCommands: ["compact"]` (additive); the driver refuses a prompt whose
first token is `/x` with `x` in `init.slash_commands` and not in `nativeCommands`, answering
"`/context` is a Claude Code command Cypher doesn't run" (`commandReply` level warning). Step 2
verifies live that ordinary text starting with `/` (a path) still reaches CC as text.

### 2.4 Wire

Additive only.

- `cypher_proto::SlashCommand` (`crates/proto/src/agent.rs:320`) gains optional fields, all
  `#[serde(default, skip_serializing_if = …)]`:
  `kind: Option<CommandKind>` (`cypher` | `runtime` | `custom` | `private`),
  `unavailable: Option<String>` (the class-3 reason), `choices: Vec<CommandChoice>`
  (`{value, label?, description, takesText}`), `group: Option<String>` (`conversation`,
  `agentModes`, `subagents`, `skills`, `yours`, `other`, `settingsShortcuts`),
  `icon: Option<String>` (a glyph key both clients map), `badge: Option<String>` (which fact
  the row shows: `goal`, `fast`, `scripts`, `orchestrate`, `explain`, `context`,
  `subagents`, `permission`), `shown_by_default: bool`, `run: Option<String>` (informational).
- `ListCommands` params (`ListModelsParams`, `crates/engine/src/rpc/params.rs:27`) gain
  `chatId?: String` and `table?: u32`. With `table: 1` the reply is the whole table for the
  chat's runtime (or `harness`'s): every row, class-3 rows with `unavailable`, private rows
  with `kind: "private"`. Without `table` (every shipped client) the reply is the **legacy
  list**: runnable rows only (no `unavailable` rows), private rows included as today, extra
  fields present but ignored (serde ignores unknown keys; Swift `Decodable` too).
- `PiSessionModes` (method name and struct kept) gains nothing required; its `goal` is filled
  from the engine's goal state for both runtimes (step 3), so shipped badges keep working.
- Engine-run command replies: idle → an assistant entry with the reply text, as a Pi command's
  notify reads today; during a turn → `Session::notice` (as the driver's `commandReply`,
  `driver.ts:629`).

What shipped clients show and can't do:

- **Desktop 0.4.10** (asks `ListCommands {harness}` with the chat's resolved harness,
  `crates/ui/src/composer/slash.rs:54-70` at `ff27ee87`): Pi chats show the same menu as
  today (plus `/goal` engine-run, custom commands once toggled in its Settings → Commands,
  which asks `harness: pi`); native chats show today's five rows plus `/goal`. Typed `/goal …`,
  `/permissions full`, `/fast` all work on both runtimes because the engine intercepts the text.
  Can't: greyed rows and reasons (class-3 rows are absent), the goal strip, editing custom
  commands, `/permissions` in the native chat's menu (its `offers_permissions` is Pi-only;
  typing it works).
- **iOS build 51** (asks `ListCommands {"harness": "pi"}` always,
  `WorkspaceStore+DeviceRelay.swift:140` at `ff27ee87`; treats every non-Pi chat read-only):
  Pi chats show today's rows (shown-by-default + typed matches), typed `/goal` works, the goal
  badge reads `PiSessionModes.goal`, `ask_user` answers work (wire unchanged, §4). Can't: drive
  native chats at all, greyed rows, goal strip, custom-command group heading.

### 2.5 Vector `protocol/vectors/commands-v1.json`

```json
{
  "version": 1,
  "about": "The engine's command table (docs/design/commands.md §2) and the one menu rule per platform.",
  "table": [
    {
      "name": "goal", "description": "Work toward one objective until it is done", "hint": "objective",
      "choices": [{"value": "status", "description": "Show the current goal"},
                  {"value": "edit", "description": "Edit the current goal objective", "takesText": true}],
      "group": "agentModes", "icon": "flag", "badge": "goal", "shownByDefault": true,
      "runtimes": {"pi": {"class": 1, "run": "engine"}, "claude": {"class": 1, "run": "engine"}}
    },
    {
      "name": "explain", "description": "Explain this session's work in a page that keeps up with the chat",
      "group": "conversation", "icon": "document", "badge": "explain", "shownByDefault": true,
      "runtimes": {"pi": {"class": 1, "run": "engine"},
                   "claude": {"class": 3, "unavailable": "The session explainer isn't in Claude chats yet"}}
    }
  ],
  "listings": [
    {"name": "legacy Pi", "params": {"harness": "pi"}, "private": ["perm"], "expect": ["goal", "fast", "…", "perm"]},
    {"name": "table, Claude", "params": {"harness": "claude-code", "table": 1}, "expect": ["goal", "…", "explain"]}
  ],
  "render": [
    {"name": "Claude chat, nothing typed", "platform": "desktop", "runtime": "claude", "query": "", "shown": [],
     "expect": [{"group": "Agent modes", "rows": [{"label": "/goal", "enabled": true}]},
                {"group": "Conversation", "rows": [{"label": "/explain", "enabled": false,
                  "detail": "The session explainer isn't in Claude chats yet"}]}]}
  ]
}
```

The rendering rule (one per platform, same inputs: table, runtime, query, the device's shown
list): a row is listed when `shownByDefault` or turned on, or when the query matches it;
`private` rows only when turned on; grouped in group order; `enabled = runtimes[rt].class != 3`;
`detail` = the reason when disabled, else `description · <hint>`; choosing a disabled row
shows the reason and sends nothing. iOS differs only where the vector says so (`platform:
"ios"` cases: `client` rows that open desktop pages are greyed "Opens on the desktop";
`settingsShortcuts` rows hidden).

Tests (each loads the file):

- `crates/engine/tests/it/commands/table.rs` `table_matches_the_vector` — the engine's static
  table equals `table`; `listings` — `ListCommands` for each `params` (fake Pi discovery
  supplies the private rows) equals `expect`.
- `crates/proto/tests/commands_table.rs` — every row decodes into a copy of the shipped
  three-field `SlashCommand` (the old decoder) and round-trips in the new one.
- `crates/ui/src/composer/slash_menu.rs` `commands_table_render_vectors` (desktop rule) —
  `command_level` over the vector rows.
- `apps/ios/CypherTests/Composer/CommandsTableTests.swift` (iOS rule) — `SlashMenu.sections`.
- `slash-commands-v1.json` stays as is (the "is this text a command" rule); the new table
  only supplies its `commands` names.

### 2.6 Execution routing

Every command goes through the engine, for both runtimes. Clients keep sending the text as
`QueueCommand` Run/Steer (or the existing RPCs for actions that have them). In
`SessionEngine::dispatch_inner` (`crates/engine/src/session/engine.rs:949`), before the turn
note and handoff brief (which already skip `/` prompts), `crate::commands::route(chat,
runtime, &request.prompt)` reads the first token with the `slash_command` rule against the
table and returns:

- `Engine(handler)` — class 1 engine-run: the handler runs (goal, fast, permissions, explain,
  scripts), writes the user entry as typed and the reply; no runtime turn unless the handler
  starts one (a goal kickoff, `/explain on`'s first prompt as an `agent_prompt`).
- `Runtime(prompt)` — class 1 shared and class 2: the prompt goes to the harness unchanged.
  Pi: `builtin_match` RPCs (`compact`, `export-html`) or Pi's command; Claude: the driver's
  `deps.command` (subagents), `/compact` passed to CC.
- `Unavailable(reason)` — class 3: user entry + reply with the reason, nothing sent.
- `Custom(expanded)` — §5: user entry shows `/name args`, the runtime gets the expansion as
  `agent_prompt`.
- `Text` — not a command: unchanged (the Claude guard of §2.3 still applies in the driver).

A command sent while a turn runs (Steer) routes the same way; its reply is a notice.

### 2.7 Clients

- Desktop: `slash_menu.rs` reads choices, group, icon, badge, `enabled` from the table rows;
  today's `choices()`, `placement()`, `icon()` and `SHOWN_BY_DEFAULT` remain only as the
  fallback for a host without `table` (an older engine). `Action::FastMode` and
  `Action::Permissions` become ordinary rows (`/fast`, `/permissions`) for both runtimes;
  `Attach files` stays the composer's own action. Settings → Commands groups the table plus a
  "Pi only" group (private rows) and the custom-commands editor (§5.4).
- iOS: `RemoteCommandCatalog.load` asks `{harness, chatId, table: 1}`; `SlashMenu.sections`
  follows the vector; `withComposerCommands` goes away when the host sends a table.

## 3. `/goal` in the engine

### 3.1 State

`crates/proto/src/goal.rs` (new):

```rust
pub struct ChatGoal {
    pub id: String,                       // rotates on start, replace, edit, resume from stopped
    pub objective: String,                // ≤ 4,000 chars (pi-goal src/tools.ts:56)
    pub status: String,                   // pi-goal's words: active, paused, blocked, usage_limited,
                                          // budget_limited, complete; new: time_limited
    pub started_at: i64, pub updated_at: i64,
    pub iteration: u32,                   // continuations sent
    pub automatic_responses: u32,         // model responses in goal-owned work this safety epoch
    pub tool_free_repeats: u32, pub last_tool_free_fingerprint: Option<String>,
    pub safety_pause: Option<String>,     // continuation_limit | no_progress
    pub token_budget: Option<u64>, pub tokens_used: u64,
    pub time_budget_secs: Option<u64>, pub active_secs: u64, pub active_since: Option<i64>,
    pub waiting: Option<GoalWait>,        // {reason, resume_at?, cause: tool|provider_error|usage_limit}
    pub stopped_reason: Option<String>,   // blocked reason+evidence, pause cause, error
    pub summary: Option<String>,          // goal_complete's summary
    pub pending: Option<String>,          // continuation intent id: single flight
    pub contract: Option<String>,         // hash of the last contract the model received
    pub set_by: GoalOrigin,               // owner | plan {bot_id, work_id}
}
```

Stored as JSON under the chat doc's `meta` map key `goal` (`SessionDoc::set_goal` /
`goal()`, like `previewCoverage`, `crates/doc/src/schema.rs:369`), host-written, synced to
every device; older clients never read the key. The host also mirrors
`{status, text}` into `PiSessionModes.goal` for shipped badges. Settings (limits, usage-limit
retry) are per host in the engine prefs, seeded once from `<agent dir>/pi-goal.json` when
present (defaults as pi-goal `src/settings.ts:21-25`: `automaticTurns 25`, `noProgressTurns 3`,
`retryUsageLimits false`).

Additive events: `AgentEvent::AssistantMessageCompleted` gains `usage: Option<MessageUsage>`
(`totalTokens`, else `input+output+cacheRead+cacheWrite`, pi-goal `README` "Token budgets");
Pi harness and driver fill it. New `AgentEvent::Compacted {auto: bool}` (never journaled,
never folded, like `ContextUsage`; clients don't decode `AgentEvent`): Pi
`compaction_end`/auto-compaction end, CC `compact_boundary`.

### 3.2 Commands (pi-goal's syntax, `README` "Commands")

`/goal` and `/goal status` reply with the summary; `/goal [--tokens 100k] [--time 2h]
<objective>` starts; `/goal edit [--tokens N] <objective>` updates without resetting usage;
`/goal pause` pauses and interrupts the current turn; `/goal resume` resumes a stopped goal or
wakes a waiting one; `/goal clear` (alias `stop`) clears without interrupting unrelated work.
Status/pause/resume/clear reject trailing text. Starting while a goal is unfinished is refused
with "A goal is unfinished: … Use `/goal edit` or `/goal clear`" unless sent as `/goal
--replace …`, which the new clients' confirm sheet sends. RPC `SetChatGoal {chatId, action,
objective?, tokens?, time?}` (forwardable) does the same for buttons and plans.

Refused in child chats, hidden bot threads, memory passes and side chats ("Goals run in
top-level chats"). A plan step may carry `goal: true`: the workspace host calls `SetChatGoal`
for the session it starts, with `set_by: plan`, instead of a plain first prompt
(`crates/engine/src/bots/work/coordinate.rs`).

### 3.3 Prompts and contract

The kickoff, resume, waiting-resume, edited-objective and continuation prompts are pi-goal's
verbatim (`src/prompts.ts:20-53`, rules `:71-88`, trust boundary and `<goal_objective>`/`<goal_id>`
blocks `:55-69`, continuation marker → Cypher's own `<!-- cypher-goal-continuation:<intent> -->`).
Engine-authored goal messages are queued with `DocHost::queue_agent_command` with a new
`command_author::GOAL = "goal"` (`crates/doc/src/commands.rs:150`); the doc entry shows a
short line ("Goal: continue (#3)") and the runtime gets the prompt as `agent_prompt`
(the Comment feature's split, `commands.rs:60-66`), so transcripts stay readable on every
client, shipped ones included. They are not the owner's words for the permission check
(author set).

The contract (pi-goal `src/goal-contract.ts:27-51`, a hidden custom message) becomes a prefix
of the next message's `agent_prompt`: every goal prompt already carries the full context; a
manual turn while a goal is active carries the active contract when `contract` differs from
what the model last got, or after a `Compacted` event; the first turn after completion,
clear or a stop carries the inactive contract once. Same text, same supersede rule.

### 3.4 Tools

`pi-runtime/tools/goal.ts` defines `goal_complete`, `goal_blocked`, `goal_wait` once, with
pi-goal's names, descriptions, schemas and limits verbatim (`src/tools.ts:56-80`, `:184-209`,
`:260-282`; `src/wait.ts:13-15`). Handlers call the engine over the agent socket
(`engine-client.mjs`): new method `GoalTool {chatId, tool, toolUseId, args}` on the agent
allowlist (`crates/engine/src/rpc/agent.rs:94`, local chat only). The engine validates exactly
as pi-goal: stale/missing id (`src/runtime.ts:1715`), empty/long/contradictory summary
(`:214-218`, `:1711`), blocker needs `repeated_turns ≥ 3`, wait clamps `resume_after_ms` to
≥ 10,000 and reports requested and effective values; it returns the result text. Pi adapter
`pi-runtime/extensions/cypher-goal.ts` (in `CYPHER_EXTENSIONS`) registers them through
`tools/pi.ts` and passes `terminate: true` for accepted complete/blocked/wait; the driver
registers them through `tools/sdk.ts` (MCP has no terminate: the result says "Stop working on
this goal now"). Tools are registered always (cache-stable schemas), as pi-goal keeps "Goal
helper names, definitions, and active prompt metadata stable".

### 3.5 Continuation

On `Done {Completed}` of a run in a chat whose goal is `active` and not waiting, the engine
counts the run's assistant messages (`automatic_responses`, only for goal-owned runs), updates
`tokens_used`, the tool-free fingerprint (pi-goal `src/safety.ts:24-74`, ported) and
`active_secs`, then checks limits (§3.6) and creates one intent (`pending`). It dispatches
the intent when the chat is settled: no run live or starting, no Pending/queued command in the
doc, no open question (`open_questions`, `crates/engine/src/session/engine/questions.rs:60`,
dead ones included), no fresh typing lease, chat not archived and hosted here. Typing lease:
new forwardable RPC `NoteComposing {chatId}`; clients send it every 3 s while that chat's
composer has focus and a non-empty draft; the engine holds the intent while the last one is
under 8 s old. The intent is re-checked at dispatch (stale goal id, status, waiting → dropped)
and dispatched once (`pending` cleared in the same doc write that queues the message).

Any non-goal Run or Steer in the chat (owner, plan, subagent result, peer) wakes a waiting
goal, supersedes a pending intent, and — when written by a person — resets the safety epoch
(pi-goal `src/lifecycle.ts:253-290`). The waking turn then ends normally and continuation
rules apply again.

### 3.6 Limits, retries, waits

- `automaticTurns` (25) and `noProgressTurns` (3) pause with `safety_pause`; resume resets the
  epoch. Token budget → `budget_limited` once usage passes it (no wrap-up turn). `--time` →
  `time_limited` once `active_secs` passes it (new; default none).
- `Done {Interrupted}` (Stop, `/goal pause`) → `paused`.
- `Done {Errored}`: a usage-limit error (pi-goal's classifier, `src/usage-limit-recovery.ts`,
  ported to `crates/engine/src/goal/errors.rs`, plus CC's rate-limit result) → `usage_limited`,
  or with `retryUsageLimits` a scheduled wait (reset hint, else 15 min,
  `usage-limit-recovery.ts:7`); context overflow that compaction could not fix → `blocked`;
  any other error → active quiet wait without deadline (`waiting.cause = provider_error`),
  woken by the next non-goal message or `/goal resume` (pi-goal `src/lifecycle.ts:553-590`).
  The runtime's own retries happen inside its run (Pi emits `Done` at `agent_settled`,
  `crates/harness/src/pi/session/run.rs:312`), so the engine never adds a retry.
- `goal_wait` deadline: an absolute `resume_at`; a timer per chat; when due and settled, one
  continuation; a failed dispatch retries once after 1 s, then stays visibly waiting (pi-goal
  `README` "External waiting").
- No continuation while an `ask_user` or permission question is open.

### 3.7 Compaction and restart

Compaction (engine-routed `/compact` or a `Compacted` event) marks the contract stale; the
next goal or manual message carries the full contract. A goal's counters live in the doc, so
nothing is lost. After an engine restart, boot reads every hosted chat's `meta.goal`: waiting
goals rearm their absolute deadline (never extended); active goals whose turn was cut off
continue once boot recovery has settled that turn (one continuation, counted); `active_since`
restarts only for active, non-waiting goals, so offline time never counts.

### 3.8 Visible on desktop and iOS

A goal strip above the composer on both clients, from `meta.goal`: objective (one line,
expands), status in pi-goal's words (`goalStatus`, `crates/ui/src/composer/slash_menu.rs:518`), `automatic 12/25`,
active time, tokens when budgeted, the wait reason, and Pause / Resume / Edit / Clear (→
`SetChatGoal`). The `/goal` badge and choice summary read the same state. A goal's
`goal_complete` summary shows as the tool result (Markdown). No new notification type: the
chat's normal "finished" notification fires when the goal stops. A **blocked** goal also waits on
the owner like a question (§14.5): its chat's session row carries it as its `asking`, so Needs you
(desktop, iOS) lists it with the strip's actions and the phone gets the usual "input" push.

### 3.9 Chats that had a pi-goal goal

Pi chats only (native Claude chats never ran pi-goal; bridge chats moved to native in phase
4b keep their old Pi session recorded in `<device root>/native-runtime/<chat>.json`). On the
first engine start with the new Runtime, for each hosted chat without `meta.goal`, the engine
reads the last `goal-state` entry of its Pi session (the reader exists:
`crates/engine/src/pi/session_modes.rs:194-211`; full shape pi-goal `src/persistence.ts:14-32`):
an unfinished goal is **carried over as `paused`** with its objective and token budget (counters
reset, a new id), and a notice "Goal carried over; resume to continue". Complete or cleared
goals and pi-goal's inert legacy queues are not carried. Nothing resumes on its own.

**What happens to such a chat (as built, §9.4).** Once per host — on the first engine start
whose Runtime has the goal tools, or when such a Runtime installs — the engine looks at every
chat it hosts that has no Cypher goal: Pi chats through their Pi session file, chats moved to
the native Claude runtime through the Pi session they left. If that session's last pi-goal
`goal-state` entry holds an unfinished goal (`active`, `paused`, `blocked`, `usage_limited`,
`budget_limited`), the chat gets a Cypher goal with the same objective and token budget,
status **paused**, a new goal id, its counters (iterations, automatic responses, tokens, time)
at zero, and the notice "Goal carried over; resume to continue". The goal strip shows it on
both clients. Nothing runs until the owner resumes it (`/goal resume` or the strip's Resume),
which sends pi-goal's resume prompt. The chat's next message tells its agent that goal mode is
inactive (pi-goal's own active contract is still in the Pi session). A complete or cleared
goal, a legacy `pi-goals` queue, and a chat that already has a Cypher goal are left alone. The
scan writes `goal-carry-over.done` in the data dir and does not run again; pi-goal's entries
stay in the Pi session files, unread.

Old-Runtime compatibility: the engine runs goals only when the active Runtime carries
`extensions/cypher-goal.ts`; on an older Runtime `/goal` stays pi-goal's on Pi (today) and is
class 3 on Claude ("Needs a newer Pi Runtime"). The new Runtime drops `@narumitw/pi-goal`;
`prune_stale_managed_packages` removes it from `settings.json` (as the squad,
`crates/engine/src/pi/runtime.rs:1514`), so no Pi loads both.

### 3.10 Differences from pi-goal

For the owner to confirm (kept accurate to what step 3 built, §9):

1. **State** lives in the chat doc (`meta.goal`, synced, visible on every device, survives a
   Pi ↔ Claude switch and an engine restart) instead of Pi session entries `goal-state`.
2. **Goal messages** are queued Cypher messages (author `goal`, a Steer command: it steers a
   parked session or starts the next turn from the chat's config) dispatched by the engine
   after `Done`, instead of `sendUserMessage(followUp)` on `agent_settled`
   (`src/runtime.ts:539`). The transcript shows a short line ("Goal: start", "Goal: continue
   (#3)", "Goal: resume"); the agent gets pi-goal's prompt verbatim. The continuation marker is
   `<!-- cypher-goal-continuation:<id> -->`.
3. **Holds:** a continuation also waits while the owner is typing (an 8 s lease the clients
   renew at most every 3 s while they edit a non-empty draft), while any question is open
   (dead ones included), while a message is queued, and while the chat is archived or hosted
   elsewhere; pi-goal checks only `isIdle` and pending messages (`src/runtime.ts:533`).
4. **Contract:** a `<goal_contract>…</goal_contract>` block ahead of the next manual message
   (pi-goal's text) instead of a hidden custom message; sent when the agent lacks the current
   one, again in full after a compaction, and the inactive contract once after the goal stops,
   completes or is cleared. Goal messages carry the full context themselves and no block.
5. **Restart:** an active goal continues by itself about 3 s after the engine starts (one
   continuation, counted); pi-goal restores the state and waits for the next settled turn. A
   turn the shutdown cut off is not a stop.
6. **Replacing:** a typed `/goal <x>` over an unfinished goal is refused ("A goal is
   unfinished: … Use /goal edit <objective>, /goal clear, or /goal --replace <objective>")
   instead of pi-goal's confirm dialog; `SetChatGoal {replace: true}` does the same. The
   clients have no confirm sheet yet (§9.3).
7. **Wall-time limit** `--time D` (status `time_limited`), off by default; pi-goal has none.
8. **On Claude** a goal tool cannot end the turn (MCP has no `terminate`): an accepted call's
   result ends with "Stop working on this goal now: end your turn without further tool calls."
   The tools are named `mcp__cypher__goal_complete` etc. there; the prompts say `goal_complete`.
   Pi keeps `terminate: true` and the bare names.
9. **Tokens** are the sum of each assistant message's usage while the goal is active, counted
   at each turn's end; the turn that completes or blocks the goal is not added (pi-goal records
   usage at completion). No branch baseline or rewind clamp. Forks and rewinds do not copy the
   goal (pi-goal keeps it in "compatible forks").
10. No managed-run RPC (`pi-goal:start`/`cancel`/`event`) and no Workflow Mutex; plans set
    goals through `start_session {goal: true}` (§9.5).
11. No TUI menu or statusline strings; the limits (automatic responses, no-progress turns,
    usage-limit retry) are edited in desktop Settings → Agents → Goals, per host, seeded from
    `pi-goal.json`. pi-goal's `rpc.enabled` has no equivalent.
12. The usage-limit classifier is ported to Rust and extended with Claude Code's wording ("hit
    your limit", "rate limit … reached"); with retry on, a usage limit waits 15 minutes — there
    is no reset-hint query (pi-goal's `readUsageReset`).
13. Legacy `pi-goals` queue states are not carried; an unfinished pi-goal goal is carried as
    paused, never active (§3.9).
14. Goals are refused in child chats, bot threads, memory passes and side chats.
15. Wake sources include any non-goal message Cypher writes (plan, subagent result, peer, an
    answer delivered as a turn), all of which pi-goal also counts as non-goal input on Pi; only
    a person's message resets the safety epoch. A table command (`/goal pause`, `/compact`) is
    neither.
16. The no-progress fingerprint lowercases and collapses whitespace like pi-goal but has no
    NFKC normalization (no Unicode normalization crate in the engine).
17. **Stops:** a person's Stop, `/goal pause` and any interrupted turn that streamed pause the
    goal; an engine shutdown, the idle reaper and a model switch (which end only parked
    sessions) do not.
18. The goal tools skip pi-goal's "current run does not own the active goal" check: any turn of
    the chat may complete, block or park its goal, the owner's own turns included.
19. A token budget ends the goal (`budget_limited`) at the turn end that passes it; no wrap-up
    turn is sent.
20. **A blocked goal goes to Needs you** (§14.5), pi-goal only shows it in its status line: the
    session row's `asking` names it (`goal:<goal id>`), Needs you settles it with the strip's
    actions, and an answer typed there resumes the goal as the owner's own message instead of
    pi-goal's resume prompt (`SetChatGoal {action: "answer"}`).

## 4. `ask_user` as one Cypher tool

- **One definition** in `pi-runtime/tools/ask-user.ts`: name `ask_user`, label `Ask User`,
  the whole parameter schema of `claude-driver/ask-user.ts:34-81` (pi-ask-user 0.17.2's,
  verbatim, including the TUI-only `displayMode`, `singleSelectLayout`, `contextExpanded`,
  `overlayToggleKey`, `commentToggleKey`, kept so the model-facing schema does not change),
  `exposure: "model-only"`, and the handler `askUserDialogs` (already there, `pi-runtime/tools/ask-user.ts:238-283`) with
  `allowCommentPreference` (moved from `pi-runtime/claude-driver/ask-user.ts:88-103`: the call's value,
  else `PI_ASK_USER_ALLOW_COMMENT`, else `<agent dir>/ask-user.json`, else off). The handler
  asks through `call.chat.dialogs()`, a `DialogUi`.
- Model-facing text, kept verbatim:
  - description: "Ask the user a question with optional multiple-choice answers. Use this to
    gather information interactively. Ask one focused question per call, or 2-4 independent
    questions together through questions. Before calling, gather context with tools
    (read/web/ref) and pass a short summary via the context field."
  - promptSnippet: "Ask the user one focused question (or 2-4 independent ones together) with
    optional multiple-choice answers to gather information interactively"
  - promptGuidelines: "Before calling ask_user, gather context with tools (read/web/ref) and
    pass a short summary via the context field." / "Use ask_user when the user's intent is
    ambiguous, when a decision requires explicit user input, or when multiple valid options
    exist." / "Ask one focused question per ask_user call by default." / "Use questions (2-4
    entries) only for independent decisions whose prerequisites are already settled; ask
    anything that depends on another answer in a later ask_user call." / "With questions, put
    every question inside questions. A top-level question is only shown as the batch heading
    and is never asked or answered." / "Do not combine multiple numbered, multipart, or
    unrelated questions into one question's text."
- **Two registrations.** Pi: `pi-runtime/extensions/cypher-ask-user.ts` (in
  `CYPHER_EXTENSIONS`) registers it through `tools/pi.ts` with `dialogs = ctx.ui`
  (`select`/`input`) — exactly the RPC path pi-ask-user takes in a Cypher-hosted Pi
  (`ctx.ui.custom()` is undefined over RPC), so the Pi harness's `extension_ui_request` →
  `InputRequested` bridge (`crates/harness/src/pi/session/ui.rs`) sees the same requests.
  Claude: `runtime.ts` registers the same descriptor with `dialogs = dialogUi(self.ask,
  toolUseId)` (the policyAsk mapping moves into `claude-driver/claude-host.ts`), still wrapped
  by `translation.wrapAsk` (`driver.ts:384`).
- **UI and answers unchanged.** Each stage is one `InputRequested` with one
  `UserInputQuestion` as today: select = options + the freeform sentinel `✏️ Type custom
  response...`; multi-select = a text prompt listing options under "Options (select one or
  more):", which the clients turn into checkboxes (`crates/ui/src/composer/wizard.rs:228-262`);
  the optional comment = a second input stage; a batch = `(i/n) question` in turn. So several
  questions, options, multi-select, free text and the comment step work as now; answers from
  another device go through `RespondInput`, Needs you reads `Session::asking`, dead questions
  stay answerable (`questions.rs`). Shipped clients need nothing.
- **Delete** `pi-ask-user` (package.json, `RECOMMENDED` in `crates/engine/src/pi/packages.rs:102`,
  pruned from `settings.json` by `prune_stale_managed_packages`), `claude-driver/ask-user.ts`
  and the `askUserTool(registered)` stub (`pi-runtime/tools/ask-user.ts:27-35`). `cypher-translation`
  keeps finding the tool by name (`features/translation.ts:1558`).
- Tests: `tools/fixtures/pi-ask-user-0.17.2.json` snapshot of pi-ask-user's model-facing
  registration, asserted byte-identical to the new Pi registration
  (`pi-registrations.staged.test.mjs`) and to the Claude descriptor's name/description/schema;
  `askUserDialogs` cases on both adapters (single, batch, multi-select, freeform, comment
  skipped/blank, cancel, timeout); harness `ui.rs` tests unchanged; the step 5 live checklist
  answers a batch from iOS on both runtimes.

## 5. Custom commands

### 5.1 Storage and sync

Registry kind `customCommands` (`KIND_CUSTOM_COMMANDS`, `crates/proto/src/commands.rs` new),
one row per command, written and read with the registry's generic records
(`put_record`/`read_records`, `crates/doc/src/registry.rs`, as `memoryStores` and
`botShortcuts`), so every device of the account has them. Row:
`{name, description, argumentHint?, body, scope: "you" | {"project": spaceId}, createdAt,
updatedAt}`; `body` ≤ 8 KiB (the registry refuses rows over 14 Ki). Older clients never read
the kind.

### 5.2 Expansion

In the engine, on the host that runs the chat (§2.6 `Custom`): the user entry keeps
`/name args`; the runtime gets the expanded body as `agent_prompt`, so every runtime — Claude
included — sees plain text. Args follow Pi's prompt templates exactly (Pi
`dist/core/prompt-templates.js:11-100`, `parseCommandArgs` and `substituteArgs`): quoted argument splitting; `$1…$9`, `$@` and
`$ARGUMENTS` for all, `${N:-default}`, `${@:-default}`, `${@:N}`, `${@:N:L}`; no recursive
substitution. Ported to `crates/engine/src/commands/templates.rs`, pinned by
`protocol/vectors/command-templates-v1.json`, also run against Pi's `substituteArgs` in a
staged test so the two never differ. No shell (`!cmd`) or `@file` expansion.

### 5.3 Names

`^[a-z][a-z0-9-]{0,31}$`. Built-in table names and their aliases are reserved (save refused:
"`/goal` is a Cypher command"). A project command shadows a "you" command of the same name in
that project's chats. A runtime-private name (e.g. `perm`) may be reused; the custom one wins
in the menu and in routing.

### 5.4 UI

Desktop Settings → Commands gains "Your commands": list, editor (name, description, argument
hint, scope, body with the placeholder help and a preview for sample arguments), delete. RPCs
`SaveCustomCommand`/`DeleteCustomCommand` (forwardable; registry write). The `/` menu lists
them under the group `yours` ("Your commands") on both clients, both runtimes; iOS lists and
runs them, no editor.

### 5.5 Existing command files

`~/.claude/commands/*.md`, `<project>/.claude/commands/*.md`, Pi's `<agent dir>/prompts/*.md`
and `<cwd>/.pi/prompts/*.md` (and Pi skills) are per-device files. Settings → Commands shows
them read-only under "Files on <device>" (host RPC `ListCommandFiles`), each with Import: a
one-time copy into a synced custom command (frontmatter `description` and `argument-hint`
kept; CC's `allowed-tools`, `model`, `!` and `@` lines dropped with a warning naming them).
Pi templates and skills keep running on Pi chats as private rows (§2.3) until imported.

## 6. Implementation plan

### Step 2 — command table + clients

- Proto: `SlashCommand` fields, `CommandChoice`, `CommandKind` (§2.4); `ListModelsParams`
  `chatId`, `table`.
- Engine: `crates/engine/src/commands/{table,route}.rs`; `dispatch_inner` routing; engine-run
  `/permissions`, `/fast` (Pi `Harness::set_fast_mode`: `/fast on|off` to a live Pi, else the
  next start; `cypher-fast-mode.ts` accepts `on|off`); class-3 replies; legacy vs table replies.
- Driver: `nativeCommands` guard (§2.3). Rust start config field.
- Desktop and iOS: rows from the table, greyed rows, actions folded into rows, Settings →
  Commands "Pi only" group.
- Tests: §2.5 vectors on engine, proto, ui, iOS; engine it `routes_each_class` (Pi + fake
  driver: class 1 never reaches the harness, class 2 does, class 3 replies, Steer route);
  driver test: `/context` refused, `/compact` and `/tmp/x` passed; old-client decode
  (`crates/doc/tests/old_client_decode.rs` gains a table row); live: `/context` on a real CC
  session is refused, a path-led message is answered.

### Step 3 — `/goal` in the engine, drop pi-goal

- `crates/proto/src/goal.rs`, `SessionDoc::{goal,set_goal}`, `command_author::GOAL`,
  `AssistantMessageCompleted.usage`, `AgentEvent::Compacted`, RPCs `SetChatGoal`,
  `NoteComposing`, agent method `GoalTool`.
- Engine `crates/engine/src/goal/` (state machine, prompts ported verbatim, limits, errors,
  timers, boot rearm, carry-over); `pi-runtime/tools/goal.ts`, `extensions/cypher-goal.ts`,
  driver registration; clients' goal strip and confirm sheet; Settings → Agents → Goals.
- Delete `@narumitw/pi-goal` (package.json, `RECOMMENDED`, prune).
- Tests: engine unit tests per transition (start/edit/pause/resume/clear/replace, stale ids,
  contradictory summary, blocker < 3 turns, wait clamp, deadline rearm after restart, provider
  error → quiet wait, usage limit, overflow → blocked, limits, no-progress fingerprint,
  typing lease hold, open-question hold, single flight under duplicate `Done`); engine it on
  both runtimes (fake Pi, fake driver) running a goal to `goal_complete`; carry-over from a
  Pi session fixture with a pi-goal `goal-state`; prompt texts equal pi-goal's (fixture
  generated from the 0.55.0 sources); tool schema fixture vs pi-goal 0.55.0; ui + iOS goal
  strip tests; live: a three-continuation goal on Pi (mock provider) and on Claude.

### Step 4 — `ask_user` and custom commands, drop pi-ask-user

- §4 and §5. Tests listed there, plus: template vector on Rust and Pi; registry round trip of
  `customCommands`; engine it expansion on both runtimes; name clash refusal; import of a CC
  and a Pi file; iOS lists and runs a custom command.

### Step 5 — parity fixes + full verification

- §1.2 plan: prompt blocks (file references, chat rendering, context files, explain) on
  Claude; `/explain` and `/scripts` class 1 on Claude; `codemode` tool on Claude with nested
  policy.
- Tests: driver test asserting the exact `systemPrompt.append` (order, bytes, stable across
  resumes); `/explain on` on Claude reaches the model as a note; codemode nested `bash` that
  needs approval asks; vector flips (`explain`, `scripts` class 1 on Claude).
- Full gates (workspace tests, npm, package staged suites, CypherTests) and a live checklist:
  every table row on both runtimes from desktop and iOS, a goal across an engine restart,
  `ask_user` batch answered from the phone, a custom command on both runtimes, shipped
  desktop 0.4.10 and iOS 51 against the new host.

## 7. Open questions for the owner

Decided by default; please confirm or overrule.

1. **Web search names**: each runtime keeps its native model-facing names (`web_search`/
   `url_context` on Pi, `WebSearch`/`WebFetch` on Claude); `web_search` is the one Cypher name
   in profiles, policy and tool kinds. Identical model-facing names would cost a Claude process
   per search.
2. **Claude Code's own commands never run** (blocked, not just hidden), `/compact` excepted.
3. **Pi-private commands** stay hidden but can be turned on for Pi chats in Settings →
   Commands, and still run when typed on Pi.
4. **Goal after an engine restart** continues by itself (pi-goal would wait).
5. **Goal replacement** needs the client's confirm (`--replace`); typed `/goal x` over an
   unfinished goal is refused.
6. **Wall-time limit** `--time`, off by default.
7. **Typing hold**: an 8 s lease, renewed every 3 s while the draft is non-empty and focused.
8. **Old pi-goal goals** are carried over as paused, never resumed automatically.
9. **No `/translate` or `/model`** commands (the chips and the picker already do it).
10. **`/export-html` on Claude** stays class 3 (an engine-side export of the chat doc is
    possible later).
11. **Skills on Claude chats** are class 3 until imported as custom commands; the engine does not
    expand Pi skills itself.
12. **Custom commands**: a project command shadows a "you" command; no `!cmd` or `@file`.
13. **Blocked goals** surface in the goal strip and, since polish step 3 (§14.5), as a Needs you
    item through the existing rule (the session row's `asking`): desktop and iOS cards with the
    strip's actions (answer and resume, edit, clear) and the phone's "input" push. Pauses, limits
    and usage stops stay in the strip.
14. **`ask_user` keeps the staged wire** (one question per `InputRequested`) rather than one
    structured card; a structured card would change every client.
15. **Goals only in top-level chats** (not child chats, bot threads, memory passes, side chats).
16. **Codemode on Claude** scripts Cypher's own tools only, not CC built-ins or owner MCP tools.
17. **`/permissions` on native chats** becomes a normal command (today Pi-only on both clients).
18. **Forks and rewinds** don't copy a goal.

## Facts in the brief that did not hold

- `pi-runtime/node_modules` does not exist in the worktree (nor at `6a03a72f`); pi-goal,
  pi-ask-user, pi-web-search and Pi were read from the step 5 Runtime tarball.
- "translation" and "model" are not commands; there is no `/translate` or `/model` anywhere.
- `/fast` is not a listed command on native chats: it is each client's own action
  (`Action::FastMode`, `SlashMenu.fastCommand`) calling `SetChatFastMode`.
- The driver's `ask_user` port is two files (`claude-driver/ask-user.ts` and the dialog flow in
  `tools/ask-user.ts`); Pi uses pi-ask-user's own registration.
- Native chats get neither codemode nor file references — and also no chat-rendering block, no
  context files and no `/explain`, although [runtimes.md](runtimes.md) §7 lists them in the
  Claude `append`.
- `AgentEvent::AvailableCommands`'s comment says the engine caches the list per harness
  (`crates/proto/src/agent.rs:683-686`); nothing in the engine reads it.
- Web search is two implementations with two names per runtime (four tools), not one name
  today.

## 8. Step 2 notes (2026-11-28)

Built on `cypher/runtime-refactor-commands` from `757ad196`, commit only.

### 8.1 What was built

- **Proto** (`crates/proto/src/agent.rs`): `SlashCommand` gains `kind`, `unavailable`, `choices`,
  `group`, `icon`, `badge`, `shownByDefault`, `run`, all optional and skipped when empty;
  `CommandKind` (`cypher`, `runtime`, `custom`, `private`, and `unknown` for a later host's kind,
  `#[serde(other)]`); `CommandChoice`. `SlashCommand` derives `Default`.
- **Engine**: `crates/engine/src/commands.rs` (`table_listing`, `route`, `engine_command_name`) and
  `crates/engine/src/commands/table.rs` (`TABLE`, one `CommandDef` per §2.2 row with a `Run` per
  runtime: `Engine`, `Shared`, `Client {pass}`, `Runtime(how)`, `Unavailable(reason)`).
  `ListCommands` takes `chatId?` and `table?` (`ListCommandsParams`,
  `crates/engine/src/rpc/harnesses.rs`). `SessionsEngine::engine_route`/`answer_command`
  (`crates/engine/src/session/engine/commands.rs`) run at the top of `dispatch_inner` and in
  `steer_augmented`: the user entry as typed, then an assistant entry (idle) or the session
  row's notice (a turn running). Engine-run in this step: `/permissions [ask|project|full]`
  (writes the row's config and the signed launch record, as the picker's `setChatConfig`; a
  live run picks the level up through the existing watcher, `live_level.rs`).
- **Pi adapter**: unchanged harness; its column of the table plus Pi's discovered list.
  `cypher-fast-mode.ts` takes `on|off` through the shared `features/fast-mode.ts`
  (`fastArgument`, `FastModeSwitch.command`).
- **Claude adapter**: `crates/harness/src/claude.rs` `CC_COMMANDS = ["compact"]`, sent as the
  start config's `nativeCommands` (vector agent-events-v1 `start`). The driver
  (`pi-runtime/claude-driver/driver.ts`) refuses `/x` when `x` is in `CLAUDE_CODE_COMMANDS` (the
  probe's list of §2.3) or in the init's `slash_commands`, and not in `nativeCommands` (absent:
  `["compact"]`): "`/context is a Claude Code command Cypher doesn't run.`" as the turn's reply.
  `/fast on|off` through `claude-driver/fast-mode.ts` `command`.
- **Vector** `protocol/vectors/commands-v1.json`: `table`, `piListed` (a Pi host's list),
  `listings` (two legacy, two table replies), `render` (5 desktop, 6 iOS cases).
- **Desktop** (`crates/ui`): `slash_menu::table_level` (the desktop rule), `is_table`,
  `command_group`, `row_enabled`, `row_detail`, `command_icon`; `Choice` is owned and read from
  the row (`choices(name, commands)`; an older host's list keeps the copies). With a table host
  the composer's only action is Attach files; `/permissions`, `/memory`, `/fast` are rows
  (choosing `/memory` opens memory, `/permissions` choices set the level here, `/fast` opens
  `on`/`off`). A greyed row shows its reason in place of the description, no badge, no
  chevron. `offers_permissions` covers native chats. `SHOWN_BY_DEFAULT` gains `permissions`
  and `memory` (offered once per device; equal to the table's `shownByDefault`, tested).
  `prefs::slash_commands::icon_for_key`, `CommandGroup::from_key`, `CommandGroup::PiOnly`
  (Settings → Commands only: the table's `private` rows, "Pi only"). Every ListCommands the
  desktop sends carries `table: 1`.
- **iOS**: `SlashCommand` gains the fields; `SlashMenu.isTable`, `enabled`, `detail`,
  `group(of:)`, `icon(for: SlashCommand)`, `icon(key:)`, `choices(for:in:)`, the table branch of
  `sections`; `withComposerCommands` adds nothing to a table. `ListCommands` carries `table: 1`.
  Picking a greyed row puts "`/name: reason`" in the composer's error line and types nothing.
  `offersPermissions` covers native chats; the native-chat `/fast` toggle stays only for an
  older host.

### 8.2 Deviations from §2

1. **`/fast` runs `shared`, not `engine`.** Both runtimes already answer a typed `/fast` through
   the one shared module (the Pi extension; the driver's own intercept), and Pi has no live
   `set_fast_mode` path to call from the engine. So the text goes to the runtime, and the
   module gained `on|off`; one behaviour, no new Pi RPC. `SetChatFastMode` stays for the
   older clients' action.
2. **The legacy reply is the harness's list unchanged**, not "runnable table rows plus private
   rows": byte for byte what a shipped client has always read (Pi: discovery + synthesized
   built-ins; Claude: `NATIVE_COMMANDS`, the same five rows). The table's rows the legacy list
   lacks (`permissions`, `memory`) are the shipped clients' own actions anyway.
3. **A Pi row this device's Pi doesn't list is greyed** "Not in this device's Pi Runtime" in the
   table reply (pi-goal turned off, an older Runtime). Routing still passes such text to Pi: it
   must not spawn Pi's discovery per message.
4. **Pi-private names typed in a Claude chat are not answered by the engine** (the engine has no
   Pi list at routing time without discovery); they reach Claude Code as text. Only Claude
   Code's own commands are refused, by the driver.
5. **The driver's list is static plus the init's**: the first prompt goes to Claude Code before
   its `system/init` arrives, so the probe's list (§2.3) stands in until then; the live run
   showed the init adding names this build doesn't know (`slides`, `artifact-diagramming`),
   which are refused from then on.
6. **Only a person runs an engine command** (not in §2): a queued command written by the
   engine's own agents (`author` set: plan, routine, peer, memory, subagent) that names an
   engine-run command is rejected "`/permissions runs only when a person sends it`"
   (`DocHost::execute`), and `/permissions` answers without changing anything in a child chat
   (its prompts are its parent agent's words), a workspace thread (its bot's level) and a side
   chat (its parent's level). Otherwise a model writing `/permissions full` into a plan step
   or a subagent task would raise a level.
7. **Choosing a greyed row**: the desktop does nothing (its reason is on the row already); the
   phone shows the reason in the composer's error line.
8. **iOS lists private rows when typed** (as build 51 does), not only "when turned on": the phone
   has no Settings → Commands. The desktop lists them only when turned on.
9. **Clients send `table: 1` without `chatId`.** Both cache the list per host and harness, so a
   chat-specific reply would leak into other chats; the bot-thread filter stays the desktop's
   own (`BOT_REFUSED_COMMANDS`). The engine takes `chatId` and greys what the chat refuses.
10. **Typed `/memory` that reaches a host** (from the phone, or an older desktop) is answered
    "`/memory: Opens on the desktop`" on both runtimes, where Pi used to get it as text.
    `/provider`, `/login`, `/logout` still go to Pi on Pi chats (its provider-auth extension),
    and are answered "Opens Settings on the desktop" on Claude chats.
11. **Strings**: one description per row (Pi's where it had one; `compact` is "Compact the
    conversation context", `fast` "Faster output on this chat's model", `goal` "Work toward one
    objective until it is done"); new choices `fast on|off`, `scripts on|off` (Pi's `/scripts`
    already took them).
12. **Old-client decode** is `crates/proto/tests/commands_table.rs` (a copy of `ff27ee87`'s
    three-field struct) and `CommandsTableTests.testShippedDecoderReadsEveryTableRow` on iOS,
    not a row in `crates/doc/tests/old_client_decode.rs`: a ListCommands reply never goes
    through the chat doc.

### 8.3 What shipped clients see now

- **Desktop 0.4.10** asks `ListCommands {harness}` and gets the harness's list exactly as before:
  the same menu in Pi chats. Typed text reaches the new engine's routing: `/permissions full`
  (0.4.10 applies it itself in a Pi chat and sends it as text from any other) now sets the
  level; `/explain`, `/scripts`, `/goal` typed in a native chat get their reason instead of
  reaching Claude Code; `/clear` and Claude Code's other commands are refused by the driver.
- **iOS build 51** asks `ListCommands {"harness": "pi"}` and gets Pi's list as before; native chats
  stay read-only on it (§2.4). A typed `/memory` in a Pi chat is now answered by the host
  instead of going to the model. Nothing it decodes changed shape.

### 8.4 Verification

- Engine it `turns/commands_table.rs` (6): `table_matches_the_vector`,
  `listings_match_the_vector`, `an_ordinary_chats_table_is_the_plain_one`, `routes_each_class`
  (Pi and native Claude recorders: `/permissions` set/ask/bad word answered and applied,
  `/explain` and `/memory` on Claude answered, `/compact`, `/fast on`, `/explain on` on Pi, a
  private `/perm` and a path-led message reach the harness unchanged),
  `a_command_during_a_turn_is_answered_beside_it` (Steer → notice, the running turn never gets
  it), `only_a_persons_message_runs_an_engine_command`. Engine unit `commands::tests` (2).
- Proto `tests/commands_table.rs` (3), ui `slash_menu` (`commands_table_render_vectors`,
  `the_table_supplies_choices_glyphs_and_defaults`, `a_table_host_lists_the_composers_commands_as_rows`),
  CypherTests `CommandsTableTests` (3), driver `modes.test.mjs` (3: `/fast on|off`, the guard,
  an engine without `nativeCommands`), `cypher-fast-mode.test.mjs` (1).
- Live, the source tree's driver against real Claude Code (CLI 2.1.321, SDK 0.3.321, haiku,
  `persistSession: false`, script `target/step2/live/run.mjs`): `/context` answered "`/context is
  a Claude Code command Cypher doesn't run.`" in 0.9 s with no Claude Code session started;
  "`/tmp/step2-not-a-file.txt — reply with just the word PATH…`" answered `PATH`.
- Not done: driving the desktop or iOS UI by hand (only the menu rules are tested); a live Pi
  chat (the Pi side is the recording harness plus Pi's unchanged extension tests).

### 8.5 Left for later steps

- ~~Step 3 flips `/goal` to `engine` on both runtimes~~ — done in step 3 (§9).
- Step 4: the `yours` group (custom commands) — clients map an unknown group key to Other until
  then; Settings → Commands' editor.
- Step 5: `/explain` and `/scripts` class 1 on Claude (vector flips).
- `subagent-config`'s `tuning` glyph has no iOS twin (the phone falls back to the command glyph).

## 9. Step 3 notes (2026-11-28)

Built on `cypher/runtime-refactor-commands` from `fb67fad0`, commit only.

### 9.1 What was built

- **Proto** (`crates/proto/src/goal.rs`): `ChatGoal` (§3.1's fields, camelCase), `GoalWait`
  `{reason, resumeAt?, cause: tool|provider_error|usage_limit}`, `GoalOrigin` (`owner` |
  `plan {botId, workId}`), `goal_status` words, `GOAL_OBJECTIVE_MAX`. `AgentEvent::
  AssistantMessageCompleted` gains `usage: Option<MessageUsage {totalTokens}>`; new
  `AgentEvent::Compacted {auto}` (a projection: never journaled, never folded). All additive.
- **Doc** (`crates/doc/src/schema.rs`): `SessionDoc::goal()/set_goal()` under `meta.goal`, and
  `goal_contract()/set_goal_contract()` under `meta.goalContract` (`active:<hash>`, `inactive`,
  `stale`); `command_author::GOAL = "goal"`.
- **Engine, pure** (`crates/engine/src/goal.rs`, `goal/prompts.rs`): the command parser
  (pi-goal's `parseCommand` plus `--time`, `--replace`), every transition (`apply_command`),
  the turn-end rules (`on_turn_end`: counters, the no-progress fingerprint, limits, errors →
  quiet wait / usage stop / blocker, interrupt → pause), `on_input` (wake, supersede, epoch
  reset), the tools' checks (`apply_tool`, pi-goal's order and words), the usage-limit and
  context-overflow classifiers, `format_status`/`goal_summary` (pi-goal's wording), the
  contract rule (`contract_for_message`), `GoalSettings` (`<data dir>/goal-settings.json`,
  seeded from `<agent dir>/pi-goal.json`), and the pi-goal carry-over reader. Prompts are
  pi-goal's verbatim, pinned by `crates/engine/tests/fixtures/pi-goal-prompts-0.55.0.json`
  (generated with node from pi-goal 0.55.0's own `src/prompts.ts` and `src/goal-contract.ts`).
- **Engine, wiring** (`crates/engine/src/session/engine/goal.rs`): per chat at most one intent
  (`ChatGoal.pending = "<kind>:<id>[:<detail>]"`, kinds start/edit/resume/wake/continue) held
  until the chat settles (no turn, no queued message, no open question, no typing lease, not
  archived, hosted here; re-checked every 0.5 s), then queued as a Steer command with author
  `goal`, visible line + pi-goal's prompt as the agent prompt; wait deadlines as tokio timers
  on the absolute `resumeAt`; a failed send retries once after 1 s, then the goal waits
  visibly. Hooks: the run task's `Done` (and a run that ends with its turn open) →
  `goal_turn_end` with the turn's tally (assistant messages, tokens, tool called, text);
  `Compacted` → contract stale; `DocHost::execute` → `goal_note_message` for every Run/Steer
  (goal-owned turn or wake/supersede/epoch reset) and the contract block for manual messages,
  and a person's Interrupt → `goal_on_stop` (paused). `/goal` is an engine-run row on both
  runtimes (`EngineCommand::Goal`). Boot: `recover_goals` (active goals get a continuation
  after 3 s; offline time never counts); `carry_over_pi_goals` once per host (§3.9).
- **RPCs** (`crates/engine/src/rpc/goal.rs`): `SetChatGoal`, `NoteComposing`, `WatchChatGoal`
  (stream `{goal, status, automaticLimit}` on every `meta` change), `Get/SetGoalSettings` (all
  forwardable), and `GoalTool` on the agent socket (local chat only). `PiSessionModes.goal` is
  filled from the engine's goal (Pi and Claude chats) wherever the host runs goals.
- **Tools**: `pi-runtime/tools/goal.ts` (the three definitions, pi-goal's verbatim, pinned by
  `tools/fixtures/pi-goal-tools-0.55.0.json` dumped from pi-goal's own `registerGoalTools`);
  Pi adapter `pi-runtime/extensions/cypher-goal.ts` (in `CYPHER_EXTENSIONS`, `terminate` on an
  accepted call); the driver registers them in `claude-driver/runtime.ts`. The driver's mapper
  fills `usage` from the message's stream usage and emits `compacted` at `compact_boundary`;
  Pi's harness fills `usage` from `message_end` and emits `Compacted` at a successful
  `compaction_end`.
- **Plans**: `start_session` gains `goal: true` (bot-tools.ts): the session's first message is
  the goal's kickoff (`set_by: plan`), the objective is the prompt.
- **Clients**: desktop `crates/ui/src/composer/goal.rs` (the strip over `WatchChatGoal`, its
  buttons, the typing lease) and Settings → Agents → Goals (`crates/ui/src/settings/goals.rs`:
  automatic responses 10/25/50/100/Unlimited, no-progress 2/3/5/Unlimited, usage-limit retry);
  iOS `Composer/GoalStrip.swift` (the strip from the doc's `meta.goal`, Pause/Resume/Clear
  through `SetChatGoal`, Edit types `/goal edit …`) and `NoteComposing` from the composer.
  The rule is `protocol/vectors/goal-strip-v1.json`, run by both.
- **pi-goal removed**: `pi-runtime/package.json` and `package-lock.json` (pi-goal and the four
  packages only it pulled in: `@narumitw/pi-tui-kit`, `grok-mermaid`, top-level `diff` 9.0.0
  and `highlight.js` 11.12.0), the engine's `RECOMMENDED` list
  (`crates/engine/src/pi/packages.rs`). It was in no pin list of `scripts/ci/release.py` and in
  no line of `scripts/package-pi-runtime.sh` (npm installed it from the lock); the script now
  copies `extensions/cypher-goal.ts` and runs `tools/goal.test.mjs`, and
  `scripts/ci/pi-runtime-smoke.mjs` loads the extension in a real Pi and asserts pi-goal is not
  bundled. The Runtime prune drops it from a host's `settings.json`
  (`pi_goal_gives_way_to_the_goal_extension`).

### 9.2 Deviations from §3

1. **`pending` holds the intent's kind** (`<kind>:<id>[:<detail>]`), not only its id: an intent
   that survives a restart must still know which prompt it sends (a resume's stopped status, a
   wake's former reason ride in `detail`).
2. **Goal messages are Steer commands**, not Runs: a Steer steers the parked session (Pi and
   the driver both park after a turn) or, with none, starts the next turn from the chat's
   config, which is exactly the continuation; a Run needs a full request the engine would have
   to rebuild.
3. **The contract marker is its own `meta` key** (`goalContract`) instead of `ChatGoal.contract`:
   it must outlive a cleared goal (the inactive contract goes after a clear). Goal messages set
   it to the active marker (they carry the full context).
4. **`WatchChatGoal` is new**: the desktop reads chats through its engine, not the doc; the
   phone reads `meta.goal` from the doc and has no status line (it shows the status word).
5. **Typing lease on edits**: both clients renew it when the draft changes (at most every 3 s,
   only non-empty), not on a timer while focused; a draft left untouched for 8 s no longer holds.
6. **No confirm sheet** for replacing an unfinished goal: the refusal names `/goal --replace`,
   and `SetChatGoal {replace: true}` exists for a later sheet.
7. **Interrupts**: only a turn that streamed (or a person's Stop) pauses; the engine's own
   interrupts of parked sessions and every interrupt during shutdown are ignored.
8. **Plans** set a goal through the `start_session` tool's `goal: true`, not a plan-step field,
   and only for a session on the workspace's own device (the goal's intents run on its host;
   the tool refuses otherwise), with the prompt as objective (≤ 4,000 characters).
9. **Old Runtime** (`extensions/cypher-goal.ts` missing): typed `/goal` on Pi passes to pi-goal
   and on Claude is answered "Needs a newer Pi Runtime" (routing), but the `ListCommands` table
   still shows `/goal` as the engine's row on Claude (the table does not know the Runtime).
10. **Boot continuation** waits 3 s for boot recovery; if recovery revives the cut-off turn, the
    continuation follows that turn instead (held while it runs). A revived goal turn re-sends
    the visible line ("Goal: continue (#3)"), not the prompt, as boot recovery re-sends every
    revived turn's visible text.
11. **No NFKC** in the no-progress fingerprint (§3.10 item 16).

### 9.3 What shipped clients see

- **Desktop 0.4.10**: typed `/goal …` works on both runtimes (the engine answers it); its `/`
  menu badge and `/goal` choices read `PiSessionModes.goal`, now the engine's goal. Goal
  messages show as their short lines. No strip, no Settings → Goals, no typing hold from it.
- **iOS build 51**: the same on Pi chats; native chats stay read-only on it (§2.4). It never
  reads `meta.goal` (`crates/doc/tests/old_client_decode.rs`
  `a_goal_in_meta_leaves_what_shipped_clients_read_unchanged`).

### 9.4 Chats that had a pi-goal goal

As §3.9 now states: carried over once per host as **paused** (objective and token budget, new
id, counters zero, notice), nothing resumes on its own, the next message tells the agent goal
mode is inactive, `/goal resume` continues it. Tested end to end in
`crates/engine/tests/it/turns/goals.rs` `a_pi_goal_goal_is_carried_over_paused`.

### 9.5 Verification

- Engine unit `goal::tests` (20) + `goal::prompts::tests` (1: pi-goal's own prompt texts), engine
  it `turns/goals.rs` (9, Pi and native Claude for each of continue → `goal_complete`,
  `goal_blocked`, `goal_wait` quiet / woken / deadline, `/goal pause` + `/goal resume`, the
  automatic limit, a restart mid-goal; plus `SetChatGoal`, the carry-over, the typing hold),
  `commands::tests` (the `/goal` routes), `pi::runtime` `pi_goal_gives_way_to_the_goal_extension`,
  doc `old_client_decode` (the `meta` keys), proto `goal::tests`.
- `pi-runtime/tools/goal.test.mjs` (6: pi-goal's definitions, the engine call, Pi `terminate`,
  the Claude adapter's names and stop note), `claude-driver/mapper.test.mjs` (`usage`,
  `compacted`; vector agent-events-v1 row "Notice: context compacted").
- ui `composer::goal` (`goal_strip_vectors`), `settings::goals`; CypherTests `GoalStripTests`.
- Gates: `cargo fmt --check` and workspace `clippy --all-targets -D warnings` clean; harness
  110 + 19 + 6 + 66 + 1, proto 129 + 12, rpc 19 + 26, doc 135 + 2 + 4, engine lib 479, engine it
  375 + the 6 pty/file-watcher/relay tests that fail only in the sandbox (all 6 pass outside
  it), ui 1283; `npm --prefix pi-runtime test` 547, `scripts/check.sh runtime` green; the full
  `scripts/package-pi-runtime.sh` 27 test invocations, 374 pass, 0 fail/skip/todo
  (`~/.cypher-development/runtime-commands/package-step3/`, no `@narumitw` in the archive);
  CypherTests 753 on "Cypher Commands Step2" (`981ACE10-B03C-49F7-A13E-D4617F4BB79E`);
  swift-format `--strict` clean; doc links verified.
- Not done: a live goal on a real Pi or a real Claude Code (the engine tests use recording
  harnesses; the tools' adapters are tested against a fake engine and the staged SDK); the
  open-question hold has no test of its own (it reuses `open_questions`); the plan path
  (`start_session {goal: true}`) has no test.

### 9.6 Left for later steps

- A confirm sheet for `/goal --replace` on both clients; the typing lease while focused.
- `ListCommands` greying `/goal` on Claude when the host's Runtime lacks the goal tools.
- Step 4: `ask_user` (the goal tools already follow the shared module's shape); step 5's live
  checklist includes "a goal across an engine restart".

## 10. Step 4 notes (2026-11-28)

Built on `cypher/runtime-refactor-commands` from `b04a86c2`, commit only.

### 10.1 What was built: `ask_user` (§4)

- **One definition**, `pi-runtime/tools/ask-user.ts` `askUserTool()`: name, label, description,
  prompt snippet and guidelines, `exposure: "model-only"`, the whole parameter schema
  (`ASK_USER_PARAMETERS`) and `pi: {executionMode: "sequential"}`, then pi-ask-user 0.17.2's
  RPC dialog flow (`askUserDialogs`): single question, batch with heading, options (strings or
  objects with any of pi-ask-user's title keys), the freeform sentinel, multi-select as a text
  input listing the options, the optional comment stage, cancel, timeout (per stage and the
  batch deadline), abort, every validation error, the "Ask requires interactive mode" text
  without a UI, and the "Waiting for user input..." progress update. `allowCommentPreference`
  (the call's, else `PI_ASK_USER_ALLOW_COMMENT`, else `<agent dir>/ask-user.json`, else off)
  moved here with pi-ask-user's own rules (agent dir `PI_CODING_AGENT_DIR` else `~/.pi/agent`;
  a broken file is an error naming its path). The handler asks through
  `call.chat.dialogs(toolUseId)` (`AskUserChat`).
- **Pi adapter** `pi-runtime/extensions/cypher-ask-user.ts` (in `CYPHER_EXTENSIONS`):
  `registerPiTools` with `dialogs = ctx.ui`, `hasUI = ctx.hasUI`. **Claude adapter**:
  `claude-driver/runtime.ts` registers `askUserTool()`; the driver's chat (`Driver.checkedChat`)
  gains `dialogs` = `claude-host.ts` `dialogUi(ask, toolUseId)` (moved from the deleted
  `claude-driver/ask-user.ts`) and `agentDir`; `translation.wrapAsk` still wraps it by name.
- **Pinned to the package itself**: `pi-runtime/tools/fixtures/pi-ask-user-0.17.2.json`,
  recorded by `tools/ask-user-fixture.mjs` from pi-ask-user 0.17.2 loaded through Pi 1.5.2's own
  extension loader (step 5's Runtime): its registration (every non-function field and the
  schema's bytes) and, for 29 scenarios, every dialog its `execute` opened on a Cypher-hosted
  Pi, every progress update and the result or error. `tools/ask-user.test.mjs` (62 tests):
  the Pi adapter's registration equals it field for field and byte for byte, and every
  scenario through the Pi adapter equals pi-ask-user's run exactly; through the Claude driver
  (fake SDK, real `Driver`) every stage is one `policyAsk` carrying the question the Pi
  harness builds from that dialog (`bridge_ui_request`), and the model reads the same text;
  a withdrawn question cancels and sends `askWithdrawn`; the owner's `ask-user.json` turns the
  comment stage on in Claude chats too.
- **Removed**: `pi-ask-user` from `pi-runtime/package.json` and `package-lock.json` (its two
  entries only — its peers are everyone's; no `npm install`), from the engine's `RECOMMENDED`
  (`crates/engine/src/pi/packages.rs`); the Runtime prune drops it from a host's
  `settings.json` (`pi_ask_user_gives_way_to_the_ask_user_extension`); it was in no pin list of
  `scripts/ci/release.py` (which reads `package.json`). `claude-driver/ask-user.ts` and the
  `askUserTool(registered)` stub are gone. The package script copies the extension, runs
  `tools/ask-user.test.mjs`, and `scripts/ci/pi-runtime-smoke.mjs` loads the extension in a
  real Pi, asserts pi-ask-user is not bundled and that Pi lists `skill:ask-user`.

### 10.2 What was built: custom commands (§5)

- **Proto** `crates/proto/src/commands.rs`: `KIND_CUSTOM_COMMANDS = "customCommands"`,
  `CustomCommand {id, name, description, argumentHint?, body, scope, createdAt, updatedAt}`,
  `CommandScope` (`"you"` | `{"project": spaceId}`), caps (body 8 KiB UTF-8, description 200,
  hint 100 characters), `valid_command_name` (`^[a-z][a-z0-9-]{0,31}$`), `custom_commands_for`
  (the shadow rule), `CommandFile`. `SlashCommand.spaceId` (optional, additive).
  `crates/proto/src/command_templates.rs`: Pi's `parseCommandArgs` / `substituteArgs` /
  `expandPromptTemplate` ported, pinned by `protocol/vectors/command-templates-v1.json`
  (generated from Pi's own functions; 20 parse, 24 substitute, 2 expand cases), which
  `pi-runtime/tools/command-templates.staged.test.mjs` runs against the staged Pi.
- **Storage and sync**: generic registry records (`WorkspaceHost::put_record`/`records`),
  synced to every device; a row's id is its scope and name (`you:<name>`,
  `project:<spaceId>:<name>`).
- **Engine** `crates/engine/src/commands/custom.rs`: `route` (the first token names a custom
  command the chat's project is offered; table names never), `with_expansion` (a wrapped
  agent prompt keeps its wrapping), `wire_row` (kind `custom`, group `yours`, icon `command`,
  `shownByDefault`, `run: engine`, `spaceId`), `command_files` (§5.5). Routing in
  `dispatch_inner` and `steer_augmented` (`SessionsEngine::custom_expansion`): the user entry
  keeps `/name args`, the runtime gets the expansion as the agent prompt (Pi and Claude alike),
  and the turn note and handoff brief apply as to any message. `table_listing` appends the
  custom rows after the table rows (filtered by the chat's project when `chatId` is given) and
  drops a private row a custom one shares a name with.
- **RPCs** (`crates/engine/src/rpc/commands.rs`, all forwardable): `ListCustomCommands`,
  `SaveCustomCommand {command, previousId?}` (refuses a table name "`/goal is a Cypher
  command`", a bad name, an empty or oversized body, a removed project, a name taken in the
  scope; a rename or new scope moves the row), `DeleteCustomCommand {id}`, `ListCommandFiles`.
- **Desktop**: `CommandGroup::Yours` ("Your commands", between Skills and Other);
  `slash_menu::table_level(…, space)` with `custom_offered` (the vector's rule); the composer
  passes its chat's project (`chat_space`) and asks the host for the list again each time the
  `/` menu opens, the kept list shown meanwhile. Settings → Commands →
  `crates/ui/src/settings/custom_commands.rs`: "Your commands" (list with scope, Edit,
  Delete… then Delete), the editor (name, description, argument hint, where: every chat or a
  project, prompt, the placeholder help, a preview with sample arguments through
  `command_templates::expand`), and "Command files on this device" (collapsed; each file with
  its source and path, or why it can't be imported as it is, and Import).
- **iOS**: `SlashCommand.spaceId`/`isCustom`, `SlashCommandGroup.yours`,
  `SlashMenu.sections(…, spaceId:)` with `customOffered`, the composer passes `chat.spaceId`;
  `RemoteCommandCatalog.load(refresh:)` asks again when the menu opens. Picking a custom row
  types `/name ` (the host expands it when sent). No editor.
- **Vector** `commands-v1.json`: listing "table, Pi, your commands" (`spaces`, `customs`: a
  owner's `/review`, a project `/review` that shadows it in space-1, a space-2 `/ship`, and a
  `/perm` that hides Pi's private `/perm`) and three render cases (`spaceId`: desktop in a
  project, desktop outside every project, iOS in the other project).

### 10.3 Deviations

1. **ask_user schema bytes.** §4 named the driver port's schema (`displayMode` as
   `anyOf: [{const}]`) as the one to keep; it was not pi-ask-user's. The shared definition
   writes pi-ask-user's TypeBox output exactly (`{type: "string", enum: […]}`, `required`
   before `properties`), so **Pi's registration is byte-identical** to pi-ask-user's. On
   Claude the schema goes through zod (`tools/sdk.ts` `zodOf`), which makes `anyOf`-const and
   string `enum` the same `z.enum`: the JSON Schema Claude Code receives is byte-identical to
   the step-3 driver's (`tools/fixtures/claude-ask-user-mcp-schema.json`, asserted in
   `driver.staged.test.mjs`). **Model-facing diff: none on either runtime.**
2. **pi-ask-user's `ask-user` skill is kept** (not in §4): it ships verbatim with its MIT
   `LICENSE` under the Runtime's `skills/ask-user/`, offered by `cypher-ask-user.ts` through
   Pi's `resources_discover`, so Pi chats keep `/skill:ask-user` and its prompt line. Claude
   chats never had it (`settingSources: []`).
3. **Not ported**: pi-ask-user's terminal UI (overlay, split pane, Tern card, `renderCall`/
   `renderResult`, the overlay/comment toggle keys, which a Cypher-hosted Pi never used: RPC
   mode has no `ctx.ui.custom()`), and its `ask:answered`/`ask:cancelled`/`herdr:blocked`
   events (nothing in Cypher or the Runtime listens). The progress update is kept on both.
4. **The template rules live in `cypher_proto::command_templates`** (the engine's
   `commands/templates.rs` re-exports them), not in the engine only: the desktop editor's
   preview expands exactly as the host will.
5. **A row id is its scope and name**, and the table reply without `chatId` carries every
   custom row with its `spaceId` for the client to pick per chat (clients send no `chatId`,
   §8.2 item 9); with `chatId` the engine filters.
6. **Custom rows are always listed** where offered (Settings → Commands' switches don't apply;
   the page edits them in their own card instead), and both clients ask the host for the list
   again each time the `/` menu opens, so a command made on another device appears without a
   restart.
7. **Expansion is not limited to a person's messages** (unlike engine commands, §8.2 item 6):
   it only turns text into text, so a plan or routine may use the owner's commands.
8. **Import opens the editor filled from the file** rather than saving at once, so a name
   Cypher refuses (`/goal`, upper case) can be changed first. File names become command names
   lower-cased with `_`, `:`, `.` and spaces as `-`; a Claude Code subfolder `git/push.md` is
   `/git-push`. Whole lines starting `!` or `@` are left out (named in the editor), with the
   frontmatter keys other than `description` and `argument-hint`.
9. **Files on this device** cover the user dirs and every project folder this device hosts
   (no project picker), and Pi skills (`<agent dir>/skills/*/SKILL.md`, body without
   frontmatter) beside prompt templates.
10. **The editor writes through this device's engine** (any device may write registry rows),
    not the Settings device picker.

### 10.4 What shipped clients see

- **Desktop 0.4.10** asks `ListCommands {harness}` (legacy): unchanged, no custom rows; typed
  `/name args` of a custom command still runs on any host with this engine (the host
  expands it). Its Settings → Commands has no editor.
- **iOS build 51**: the same (legacy list, typed commands work on Pi chats).
- `ask_user`: the wire is unchanged (one `InputRequested` per stage), so every shipped client
  answers it as before, from any device and in Needs you.

### 10.5 Verification

- Engine it `turns/custom_commands.rs` (2): two engines bridged through the mock registry
  server — saved on A, synced to B, listed in B's table for both runtimes (and filtered for a
  chat outside the project), run on a Pi chat and a native Claude chat with quoted and default
  arguments (the harness gets the expansion, the transcript the typed text), a project
  command in its project only, a rename that moves the row on both devices, a delete; a
  custom command steered into a running Claude turn arrives expanded. `commands_table.rs`
  `listings_match_the_vector` saves the vector's customs and matches its reply. Engine unit
  `commands::custom` (4), `pi::runtime::pi_ask_user_gives_way_to_the_ask_user_extension`;
  proto `commands` (4), `command_templates` (1); doc `custom_commands_round_trip_and_fit_a_row`.
- `tools/ask-user.test.mjs` (62), `command-templates.staged.test.mjs` (2),
  `pi-registrations.staged.test.mjs` (ask_user through Pi's loader is the fixture's),
  `driver.staged.test.mjs` (the MCP schema pin); phase2b's batch test on the shared tool.
- ui `settings::custom_commands` (2), `slash_menu` render vectors (3 more cases); CypherTests
  `CommandsTableTests` (2 more).
- Gates: `cargo fmt --check` and workspace `clippy --all-targets -D warnings` clean; harness
  110 + 19 + 6 + 66 + 1, proto 134 + 12, rpc 19 + 26, doc 136 + 2 + 4, engine lib 484, engine it
  377 + the 6 pty/file-watcher/relay tests that fail only in the sandbox (all 6 pass outside
  it), ui 1285; `npm --prefix pi-runtime test` 609, `scripts/check.sh runtime` green; the full
  `scripts/package-pi-runtime.sh` 29 test invocations, 439 pass, 0 fail/skip/todo
  (`~/.cypher-development/runtime-commands/package-step4/`; nothing named pi-ask-user in the
  archive, `runtime.json` plugins without it, the smoke's real Pi lists `skill:ask-user`);
  CypherTests 755 on "Cypher Commands Step2" (`981ACE10-B03C-49F7-A13E-D4617F4BB79E`);
  swift-format `--strict` clean on the changed Swift files; doc links verified.
- Not done: a live Pi or Claude Code turn calling `ask_user` (the Claude side is the real driver
  on a fake SDK; the Pi side is pi-ask-user's recorded run, so the Pi harness's ui.rs path is
  unchanged and its tests stand); clicking through the desktop editor or the phone's menu by
  hand (rules and RPCs are tested, the views only built).

### 10.6 Left for step 5

- The live checklist: an `ask_user` batch with a comment answered from the phone on both
  runtimes, a custom command made on the Mac and run from the phone on Pi and Claude, Import
  of a real `~/.claude/commands` file.
- The editor has no unsaved-changes guard and no reorder; the phone has no editor (§5.4).

## 11. Step 5 notes (2026-11-28)

Built on `cypher/runtime-refactor-commands` from `37cc32f5`, commit only. Part A of step 5: the
§1.2 parity fixes and every gate from a clean build; part B (a separate session) runs the live
checklist of §6 "Step 5" in a dev instance with the package below.

### 11.1 What Claude chats get now

Before this step a native Claude chat's `systemPrompt.append` was the owner's (or a profile's)
prompt with the memory section, the Cypher tools' notes and the delegation section (§1.2). Now it
is, in Pi's order (`pi-runtime/features/prompt-blocks.ts` `claudeAppend`):

1. `FILE_REFERENCES` (moved from `extensions/cypher-file-references.ts`, which re-exports it);
2. the chat-rendering block (`CHAT_RENDERING` of the app's `crates/harness/src/pi/chat-rendering.ts`);
3. the owner's (or a profile's) prompt and the memory section, as before;
4. the Cypher tools' notes, then the delegation section, as before;
5. the `/explain` tracking block (`trackingBlock` of the app's `explain.ts`) when the chat's
   explainer is on at the start;
6. the project's context files as Pi's `<project_context>` section: Pi's own
   `loadProjectContextFiles` (the Runtime's copy, patched to the cwd; the agent dir's
   `AGENTS.md`/`CLAUDE.md` first, never an ancestor's), rendered as Pi renders it.

Pi's addendum is `FILE_REFERENCES`, the chat-rendering block, the owner's prompt and memory, then
the explain block, and its `<project_context>` follows the addendum; the tool notes and the
delegation section have no addendum slot on Pi (they are Pi's tool and rules sections), so they
sit where they were. Every part is fixed at the driver's start: the prompt is byte-stable across
turns and resumes (driver test). A change after the start reaches the model as a
`<system-reminder>` note ahead of its next message, as `/orchestrate` does (§15.16): `/explain`
on (the tracking block), `/explain off`, `/scripts off`, `/scripts on`. What the model was told
last is recorded in the sidecar (`cypher-explain.given`, `cypher-codemode.given`), so a later
driver of the chat knows it.

Commands:

- **`/explain`** (class 1 on Claude, `claude:explain`): `claude-driver/chat-modes.ts` runs the
  app's `explain.ts` (`parseArgs`, `firstPrompt`, `statusText`, `STOPPED_TEXT`, newly exported
  so both use one text); its state is Pi's `cypher-explain.state` entry in the chat's sidecar.
  `/explain [focus]` saves the state and sends `firstPrompt` as the turn's prompt (the note with
  the tracking block ahead of it), as Pi's `sendUserMessage`; `status` and `off` answer as Pi's
  notify does (the turn's reply when idle, a notice during a turn).
- **`/scripts`** (class 1 on Claude, `claude:codemode`): Pi's replies ("Scripts on.", "Scripts
  off.", "Scripts are not available in this chat." where a child's profile leaves `codemode`
  out); Pi's `cypher-codemode.state` entry in the sidecar; on by default as on Pi.
- **`codemode`** (`pi-runtime/tools/codemode.ts`, offered on `runtimes: ["claude"]`, so Pi
  keeps its built-in): Pi's name, schema, intro, guidelines, script globals and result format
  (`Script completed`/`Script failed`, `Wall time`, `Output:`, `==> text N/M <==`,
  `<console_output>`, the token budget with the whole output in a temp file, `Script error:`
  with the calls made), run in `@earendil-works/pi-codemode`'s `CodemodeSandbox` (QuickJS worker,
  256 MiB heap, the `// @options:` line). Scripts call the chat's Cypher tools (the checked
  tools, Pi's `read` and `find` too, bot/memory/goal/subagent tools), not `model-only` ones
  (`ask_user`) and not CC's built-ins or the owner's MCP servers (open question 16). Each nested
  call first takes the PreToolUse decision its direct call gets (`ClaudePolicy.decide` for
  `mcp__cypher__<name>`), then runs the tool's handler with the chat, which decides as for a
  direct call (`guarded`); an owner question or a `bash` process group belongs to the script's
  call id. `store()`/`load()` use Pi's `codemode-store` entries in the sidecar. The transcript
  drops the status block as the Pi harness does (`mapper.ts` `withoutCodemodeHeader`).
- The Claude host lists `/explain` and `/scripts` (`NATIVE_COMMANDS`, vector `nativeCommands`),
  so shipped clients' legacy menus offer them on native chats; `read_claude` reads both
  switches from the sidecar for the `/` menu's badges.

### 11.2 Deviations from §1.2

- **No `.txt` files, no `cypherPrompt` field.** §1.2 planned to move the chat-rendering and
  explain texts into `prompt/*.txt` and have Rust send their text. Instead the start config names
  the very files the engine already writes for Pi's `-e` (`chatRenderingModule`, `explainModule`,
  beside `botToolsModule`/`memoryToolsModule`; the agent-events vector's start config gained the
  two keys), and the driver imports them. Each text still exists once, `/explain`'s rules run
  from the same file on both runtimes, and the Rust side carries no prompt text. An engine that
  names neither (older) gives Claude chats the file references and context files only, and
  `/explain` answers "needs a newer Cypher" rather than reaching Claude Code.
- **Pi's order, not §1.2's.** §1.2 said cypherPrompt, file references, context files, then the
  rest; the driver follows Pi's prompt instead (§11.1) so the same blocks sit in the same order
  on both runtimes.
- **Context files through Pi's loader, not a port.** The driver calls the Runtime's own
  (patched) `loadProjectContextFiles`; the staged file-references suite checks that the driver's
  section equals the `project_context` section Pi builds from the same files and that an
  ancestor's `AGENTS.md` stays out. Pi's loader also reads `AGENTS.override.md` and uppercase
  `.MD` names first, which §1.2 did not mention; `CLAUDE.local.md` is not read (as §1.2 said).
- **`codemode` is registered for the session, the switch enforced in its handler.** §1.2 said
  the driver adds or removes `mcp__cypher__codemode` at the next start. A session's MCP tools are
  fixed when Claude Code starts, so a `/scripts on` after an off start would have waited for the
  next driver; instead the tool is always offered (unless a child's profile leaves it out), a
  call while scripts are off is refused ("Scripts are off in this chat …"), and the model is told
  by note. The prompt and tool list stay byte-stable across toggles.
- **Scripts may call `read` and `find`.** D3 keeps them off Claude chats' direct tool list (CC's
  Read and Glob serve them), but a script cannot reach CC's built-ins; the Pi descriptors are
  in the chat's list already, so scripts call them, decided by the same policy library.
- **`@earendil-works/pi-codemode` is now a direct dependency** of `pi-runtime/package.json` (it
  was installed only as Pi's dependency, same version 1.5.2); the lock's root list gained the one
  line by hand (the package entry was already there).
- **Script description is shorter than Pi's in one line.** Pi's globals list `searchTools()` and
  `describeNamespace()` for unlisted MCP tools; on Claude every callable tool is listed, so the
  tool offers `ALL_TOOLS` and `describeTool()` only, and no `models.*` (Pi's model registry is
  not the Claude chat's). Images from `image()` pass through as image parts (Pi also saves them
  to a temp file and names the path).
- **Pinned things changed on purpose:** `NATIVE_COMMANDS` and the vector's `nativeCommands`
  (two rows added, so the ui and iOS legacy-menu tests and `subagents.test.mjs`'s filter
  changed), `commands-v1.json` (the two Claude columns, the legacy Claude listing, the Claude
  table reply, four render rows), `tool-kinds-v1.json` (an `mcp__cypher__codemode` row with its
  Pi twin), the agent-events start config. Pi's registrations are untouched:
  `pi-registrations.staged.test.mjs` passes against the same fixtures, the Pi extensions only
  import the moved constants.
- Driver tests that asserted the prompt *starts with* the owner's text now strip the leading
  file-references block (every Claude chat's prompt opens with it, children included, as on Pi).

### 11.3 What shipped clients see

Desktop 0.4.10 and iOS 51 ask `ListCommands` without `table` and get the harness list: a native
chat's now has `explain` and `scripts` between `compact` and `orchestrate` (their legacy menus
place them as on a Pi chat). Typed `/explain` and `/scripts` reach the driver, which runs them.
New clients get the table with both rows enabled on Claude.

### 11.4 Verification

- New tests: `claude-driver/chat-modes.test.mjs` (7, fake SDK): the exact `systemPrompt.append`
  (every block's bytes and order, the explain block after a resume, the same bytes on a second
  resume), an engine that names no app files, `/explain` (the first prompt with the tracking
  note ahead of it, status, off told once, the sidecar's Pi entries), `/scripts` (Pi's replies, a
  call refused while off, the note each way), `codemode`'s nested `bash` that needs approval
  (the `policyAsk` carries the script's call id; Allow → the script goes on, Deny → `Script
  failed` naming the call; a PreToolUse refusal never reaches the handler; `store`/`load`), a
  child without `codemode`, the transcript without the status block, the host's two rows equal
  to Pi's registered descriptions. `driver.staged.test.mjs`: the tool in pi-codemode's real
  QuickJS sandbox (parallel nested calls, an `outputSchema` tool's structured value, store,
  `ALL_TOOLS`, a refused call, a bad options line). `cypher-file-references.staged.test.mjs`:
  the driver's `<project_context>` equals Pi's section from Pi's patched loader (agent dir +
  cwd, no ancestor). Rust: harness `a_native_chat_lists_the_vectors_commands` (descriptions from
  the table vector), `tests/claude.rs` (the start frame names both app files), engine
  `routes_by_class_and_runtime`, `session_modes` (both switches from a sidecar),
  `commands_table::routes_each_class` (cc `/explain on`, `/scripts off` reach the harness; class
  3 now shown with `/export-html`); ui and iOS legacy-menu tests and CommandsTableTests.
- Gates, from `cargo clean` (8.7 GiB removed; the sandbox could not delete Xcode's derived data
  under `target/`, so the clean ran outside it): `cargo fmt --all -- --check` clean; `cargo
  clippy --workspace --all-targets -- -D warnings` clean; `cargo test --workspace
  --no-fail-fast` in the sandbox 2903 passed, 11 ignored, 6 failed — the pty/file-watcher/relay
  tests of engine it `repos::repos_diffs_terminals` and
  `sync::device_routing::terminal_stream_proxies_over_the_relay` ("could not open a pty …
  Operation not permitted"); outside the sandbox that filter runs 26, all pass (the 6 included).
  Among them: engine lib 484, engine it 377 + 6, harness 110 + 19 + 6 + 66 + 1, proto 134 + 12,
  doc 136 + 2 + 4, rpc 19 + 26, ui 1285, sync 72 + 23.
- `npm --prefix pi-runtime test` 616 (609 + 7), `scripts/check.sh runtime` green (616 + the 7
  bot-tools tests); `python3 scripts/tests/check-doc-links.py` verified; swift-format `--strict`
  over `apps/ios/Cypher`, `CypherTests`, `CypherUITests` (the `ios` stage's whole-tree lint)
  clean.
- The full `scripts/package-pi-runtime.sh` (Node 24.19.0, outside the sandbox): exit 0, 30
  `node --test` invocations, 448 pass, 0 fail/skip/todo/cancelled, plus the RPC smoke.
  `~/.cypher-development/runtime-commands/package-final/cypher-pi-runtime-1.5.2.6-macos-arm64.tar.gz`
  (215 889 843 bytes, sha256 `4ff34fac…a972`, `minimumCypherVersion` 0.4.11): no path names
  pi-goal or pi-ask-user, `runtime.json` plugins are pi-devin, pi-better-compaction,
  pi-codex-tools, pi-provider-newapi, pi-web-search; it has `features/prompt-blocks.ts`,
  `tools/codemode.ts`, `claude-driver/chat-modes.ts` and `npm/node_modules/@earendil-works/pi-codemode`.
- CypherTests 755, 0 failures, on "Cypher Commands Step2" (`981ACE10-B03C-49F7-A13E-D4617F4BB79E`),
  from empty derived data (the first run, before the clean, failed one test,
  `testChoicesComeFromTheRowAndGreyedRowsOpenNone`, which used `/explain` as Claude's greyed row;
  fixed in `f018c11f`).
- Live probe (outside the sandbox): the final package's own `claude-driver/main.mjs` against
  real Claude Code (Haiku 5.5, low effort, `persistSession: false`, the app's two files from the
  worktree, a cwd inside this worktree with its own `AGENTS.md`): the model read the cwd's
  codeword, saw `<file_references>` and `<cypher_rendering>`, and did not see the worktree root's
  `AGENTS.md` (an ancestor); `mcp__cypher__codemode` ran `tools.ls` and the transcript's result
  was `AGENTS.md\nnotes.txt` (no status block); `/scripts off` answered "Scripts off." and the
  next turn the model said scripts are off without calling the tool (so the refusal itself was
  only seen in tests); `/explain status` answered "The session explainer is off."
- Not done: `/explain` writing a page live (its prompt and note are the app's texts, tested);
  a nested call asking the owner live (tested on the fake SDK); anything through the engine or
  the clients live — part B.

### 11.5 For part B to look at live

- On a native chat from the desktop and the phone: `/explain` (the page appears, later replies
  patch it, `/explain off` stops it), `/scripts off`/`on` and the `/` menu's badges for both
  (read from the sidecar now), a script whose nested `bash` needs approval (the question should
  sit on the Scripts row; Allow/Deny from the phone).
- A reply's file paths as chips and a Mermaid block in a Claude chat (the new blocks); a project
  with an `AGENTS.md` (read) inside a folder with its own (not read).
- Shipped desktop 0.4.10 and iOS 51 against this host: a native chat's legacy `/` menu now lists
  `/explain` and `/scripts`; check they run and that 0.4.10's own handling of the two (Pi-only
  badges, choices) does nothing odd on a Claude chat.
- An old chat resumed: Claude Code may keep its first prompt (`systemPrompt.snapshot`), so an
  older native chat might not show the new blocks until a new chat; check one.
- The first turn of the live probe took ~46 s (Claude Code's start plus the translation setup's
  wait); compare with a Pi chat's first turn on the same instance.

### 11.6 Facts in the brief that did not hold

- "Script calls through the same permission check as direct calls": for Cypher's own tools the
  direct call's PreToolUse step is an unconditional allow (`ClaudePolicy.decide`: their
  handlers decide); the nested calls take that step too, and the real check is the handler's,
  as for a direct call. Nothing extra was invented for scripts.
- "Keep Pi's registrations byte-identical where the staged pi-registrations test pins them":
  nothing pinned had to change; Pi's codemode and every Pi registration are untouched.
- `cargo clean` does not run in the sandbox here: it stops at `target/ios-unit-tests`
  ("Operation not permitted"); it was run outside.
- §1.2's context-file rule left out that Pi's loader reads `AGENTS.override.md` (and `AGENTS.MD`,
  `CLAUDE.MD`) too; the driver uses Pi's loader, so it follows Pi exactly.

## 12. Step 5 part B notes (2026-11-28)

The live checklist of §6 "Step 5" and §11.5, on `cypher/runtime-refactor-commands` from
`41ee9dae`, commit only. Three things failed or misbehaved live; each is fixed in its own commit
with a test (§12.3), and the affected gates and live items were run again.

### 12.1 Setup

- Private instance `runtime-commands` in **dev** mode (the phone needs the local Edge; the local
  mode of the earlier try-out has none): `~/.cypher-development/dev-{engine,ui}-runtime-commands`,
  built from this branch with `development,dev-capture`; local Edge (`apps/edge`, `wrangler dev`
  on 27640, `node_modules` symlinked from the main checkout and removed after); permission control
  on, with "ask" for writes outside the project, protected and sensitive paths and escalations.
- Runtime: part A's `package-final` tarball, byte-identical, served by `python3 -m http.server`
  with a manifest copy whose `minimumCypherVersion` is 0.4.10 (the engine reads the minimum from
  the manifest only, `pi/runtime.rs` `install_inner`), installed by `InstallPi`.
- Claude chats: the owner's subscription, Claude Haiku 5.5 at Low. **Pi chats ran on a mock
  provider** (no API-key provider on the instance): a `models.json` provider `mocklm`
  (`openai-completions`) pointing at a scripted local server (the refactor step's mock, plus a
  `/goal` script: an objective containing MOCKGOAL works one turn, then calls `goal_complete`
  with the prompt's goal id on the first continuation).
- Phone: the CypherDev bundle on "Cypher Commands Step2" (`981ACE10-…`, iOS 27.2), driven by
  `ScreenshotRigUITests`. Shots and element dumps: `~/.cypher-development/runtime-commands/shots/`
  (`b*` desktop, `ios-*` phone); helpers, mock and logs: `…/runtime-commands/partB/`.

### 12.2 Checklist

*Seen* = observed live (screen, or the files/logs named); *tested only* = covered by tests, not
observed.

| # | Item | Result |
| --- | --- | --- |
| 1 | The same `/` list on a Claude and a Pi chat, greyed rows included | **Seen**, desktop and phone. Both list Attach files, `/compact`, `/explain`, `/memory`, `/permissions`, `/goal`, `/fast`, `/scripts`, `/orchestrate`, `/subagent-status` (`b07-slash-claude-full*`, `b09-slash-pi-top`/`-last`); typed `/ex` and `/subagent` show `/export-html` ("Export runs in Pi chats only") and `/subagent-config` greyed on Claude, enabled on Pi (`b08-slash-claude-ex`/`-subagent`, `b09-slash-pi-ex`/`-subagent`). Phone: the same rows by identifier on both chats, `/memory` greyed "Opens on the desktop" (`ios-03-slash-claude-top`, `ios-03-slash-pi-top`, dumps `ios-03-slash-*.txt`), `/export-html` greyed on Claude (`ios-09-slash-ex-claude`). |
| 2 | `/compact` on both runtimes | **Seen.** Claude: "Context compacted" (`b12-compact-claude`). Pi (mock): "Context compacted: 120 → 37797 tokens" after two long messages (`b11-compact-pi-big2`; the "before" figure is the mock's fake usage). A Pi session too small to compact is refused by Pi itself (`b10-compact-pi`, §12.4). |
| 3 | `/goal` on Claude: complete, blocked, paused and resumed; once on Pi; the strip on both clients | **Seen.** `goal_complete` (`b14-goal-claude-active`/`-done`); the automatic-response safety pause at 26/25 (`b15-goal-blocked-2`); `/goal edit` + `/goal resume`, then `goal_blocked` after three checks (`b16-goal-edited`, `b16-goal-resumed-1`); a running goal paused by `/goal pause` (`b17-goal-running`, `b17-goal-paused`), then resumed **from the phone's strip** (`ios-04-goal-paused`, `ios-04-goal-resumed`); `/goal clear` (`b48-goal-cleared2`). Pi (mock): kickoff, one continuation, `goal_complete` accepted, strip "complete" (`b18-goal-pi-done`). |
| 4 | `ask_user` batch answered on desktop, another on the phone; Needs you shows it | **Seen.** Desktop, Claude: three questions — single choice + comment, multi-select (Apple, Cherry), free text — answered; the model reported "Blue (like the sky), Apple and Cherry, Lisbon" (`b19-ask-desktop-2`, `b21-ask-*`). Phone, Pi (mock): a three-question batch with a comment, a multi-select and free text; the tool result reached the model (`ios-05-ask-*`, mock log). Needs you: a workspace routine on Claude asked; listed on the desktop sidebar card and page (`b22-workspace`, `b22-needs-page`) and on the phone's Needs you sheet, first answer given **from the phone** (`ios-06-needs-you`, `ios-06-needs-you-q2`). The routine's multi-select follow-up could not be answered on either client (§12.4, pre-existing). |
| 5 | A custom command: made on desktop, on the phone, run with args on both runtimes; one imported from a command file | **Seen.** Settings → Commands → New command `/shout word [tag]` with the preview (`b26-*`, `b27-saved`); import of a scratch `<project>/.claude/commands/count-lines.md` with the "Import leaves out allowed-tools" warning (`b28-command-files`, `b29-imported`). "Your commands" in the Claude menu (`b31-slash-yours-claude`); `/shout hello CUSTOM-9` on Claude → "HELLO CUSTOM-9" (`b32-shout-claude`); `/count-lines notes.txt` → "3 IMPORTED-OK" (`b33-countlines-claude`); `/shout pi 'TAG two'` on Pi — the mock got the expansion with the quoted argument whole (`b34-shout-pi`, mock log). Phone: "YOUR COMMANDS" with `/shout` (`ios-07-slash-shout.txt`), `/shout phone PHONE-1` sent from the phone → "PHONE PHONE-1" (`ios-07-shout-phone`). |
| 6 | Codemode, file references and `/explain` on Claude | **Failed, then fixed and seen.** `/scripts off`/`on` replies (`b35-scripts-off`, `b37-scripts-on`) — but the menu kept "On" after `/scripts off` sent as a new chat's first message (`b35-scripts-off-badge`, fixed: §12.3 b); a script's nested `read` failed (`b38-script-asking`, fixed: §12.3 a). After the fixes: a script calling `read` and a `bash` with `escalate` → the owner's permission request (`b39-script-approval`, phone `ios-08-script-perm`), **allowed once from the phone**, the script went on (`ios-08-script-allowed`, `b40-script-done-desktop`); `/scripts off` before the first prompt shows Off at once (`b46-staged-badge`) and the model answered "No" (`b47-staged-after-prompt`); `/scripts off` from the phone → its menu reads Off (`ios-09-scripts-off-badge.txt`). File references and Mermaid: `notes.txt:2` as a chip, the flowchart drawn (`b41-filerefs-mermaid`; a bare `AGENTS.md` stays code by the desktop's rule, `markdown/code_ref.rs`). Context files: the project's `AGENTS.md` codeword read, the inner folder's not (`b04-cc-codeword`). `/explain`: the page written, patched by the next reply ("Updated · 2 edits"), the badge On, `/explain off` → no update after the next edit (`b42-explain-on`, `b43-explain-patched`, `b44-*`). |
| §11.5 | First turn of a new Claude chat vs a Pi chat | **Seen:** 3.4 s to "READY" on a fresh Claude chat (translation off), 1.8 s on a fresh Pi chat with the mock. Part A's 46 s included the translation setup's wait. |
| §11.5 | Shipped desktop 0.4.10 / iOS 51 against this host; an older native chat resumed | **Not done** (no 0.4.10 or build-51 binary was run; every chat here was made at this build). Tested only: the legacy listing tests of §11.4. |

### 12.3 Fixes (commit only)

- **a. `7b9313e6` runtime: a script's nested `read` on a Claude chat.** `tools.read` failed with
  "Cannot read properties of undefined (reading 'includes')": Pi's read checks
  `ctx.model.input.includes("image")` on every call, and the driver's factory context named the
  model as `{provider, id}` only. `piToolModel` adds `input: ["text", "image"]`. The fake-SDK tests
  never ran Pi's real read; `driver.staged.test.mjs` now does, with the driver's shape (and shows
  the old shape throwing).
- **b. `849aa05b` runtime + engine: a switch set before a Claude chat's first prompt.** The sidecar
  is named by the CC session id, so a `/scripts off` (or `/orchestrate on`, `/explain off`) before
  any prompt lived only in the driver's memory: the `/` menu showed the old value, and a driver
  closed before the first prompt lost it. The driver now stages such entries in
  `cypher-chat-<chatId>.cypher.jsonl` in CC's project folder (read back by the chat's next driver,
  moved into `<session>.cypher.jsonl` at init); the engine's `claude_sidecar_file` reads the staged
  file while the chat has no session. Tests: `chat-modes.test.mjs` (staged, survives a new driver,
  moved at init, a resume never stages; fails without the fix), harness
  `a_chat_with_no_session_stages_its_sidecar_under_the_driver_s_name`, engine it
  `the_slash_menu_reads_a_switch_set_before_the_first_prompt`.
- **c. `2d2b0393` engine: goal replies quote the objective as one sentence.** "/goal … verify it."
  replied "Goal started: … verify it.. Automatic work …"; start, replace, unfinished and resumed
  replies add a period only when the objective has no closing `.`, `!`, `?` or `…`
  (`a_reply_quotes_the_objective_as_one_sentence`).

Live re-check after the fixes: the instance's installed driver files were replaced by the new
package's (byte-identical to it) and the engine rebuilt and restarted; items 3 (sentence) and 6
were run again (shots above).

### 12.4 Seen, not fixed

- **A routine's question that takes more than a pick can't be answered (pre-existing, both
  clients, also on `main`; fixed by answering it in the card, §13).** Needs you answers a single-choice question in place; for a
  multi-select, free-text or batch question it offers "Answer in the session", which opens the
  routine's hidden thread read-only: the desktop panel's thread view (`PanelItem::Thread`) and
  the phone's `SessionView` (`isReadOnlyThread` shows "Only the workspace writes here." before it
  checks for an open question) never show the question card (`b23-answer-in-session-desktop`,
  `ios-06-session-q2`). The routine run in this instance was left waiting. Two ways out for the
  owner to pick: answer every question kind in the Needs you card, or show the question card
  (only) in a read-only thread while it asks.
- Needs you cards show ask_user's freeform sentinel literally ("✏️ Type custom response…") as a
  third answer button on both clients (`b22-needs-page`, `ios-06-needs-you`), where the
  session's own question card turns it into "Write a different answer…". Pre-existing; fixed
  in §13 (the card uses the composer's words on each client); **done, §14.1**: one shared rule
  for the sentinel everywhere it is read (the engine counted it as the owner's word).
- A Pi `/compact` on a session too small to compact shows Pi's refusal as "Error: harness protocol
  error: compact: Nothing to compact (session too small)" and "Run failed" (`b10-compact-pi`).
  Pre-existing (Pi's `compact` RPC throws; `pi/session/setup.rs` reports it as an error).
  **Fixed, §14.2**: the notice "Nothing to compact yet" on both runtimes.
- The transcript's rows for a batch's later stages read "Your answer" / "Optional comment" rather
  than the question (both clients, both runtimes; `b21-ask-answered`, `ios-05-ask-q3b`). Pre-existing.
- Goal messages show as "↳ Steer" bubbles ("Goal: start", "Goal: continue (#3)"): as built (§9.2:
  goal messages are Steer commands), but the label reads oddly for an engine message.
- Escape on an open question dismisses it, which stops the turn; with a goal running the strip
  then reads "paused · Stopped by you" (`b48-goal-cleared`). As designed, noted.
- Once, the desktop transcript of a brand-new chat was blank while its first permission request
  was open (`b39-script-approval`); the same transcript rendered normally afterwards. Not
  reproduced, not investigated.
- `cargo test` engine it `bots::network::an_engine_start_pulls_every_room` failed once in the full
  parallel run (the Mac was loaded: this instance, the simulator) and passed alone.

### 12.5 Verification

- `cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- `cargo test -p cypher-harness -p cypher-engine --no-fail-fast`: harness 111 + 19 + 6 + 66 + 1;
  engine lib 485; engine it 377 passed, 7 failed in the sandbox — the 6 pty/watcher/relay tests
  of §11.4 (outside the sandbox `repos_diffs_terminals` + `device_routing`: 33 passed) and the
  flaky network test above (passed alone).
- `npm --prefix pi-runtime test` 617; `scripts/check.sh runtime` green (617 + 7).
- `scripts/package-pi-runtime.sh` (Node 24.19.0, outside the sandbox): exit 0, 30 `node --test`
  invocations, 450 pass, 0 fail/skip/todo; package at
  `~/.cypher-development/runtime-commands/package-partB/`.
- Not rerun: cypher-ui and CypherTests (no client code changed), the other crates.
- `python3 scripts/tests/check-doc-links.py` clean.

### 12.6 Facts in the brief that did not hold

- "Needs you shows it": Needs you lists only questions from sessions a workspace runs (a plan's
  workers, a routine's run), not an ordinary chat's; the item was shown with a workspace routine.
- "A ~/.claude/commands-style file": `ListCommandFiles` also reads `<project>/.claude/commands`, so
  the scratch file went into the smoke project, not the owner's `~/.claude/commands`.
- The try-out recipe (`refactor-try/di.sh`) runs the instance in local mode; the phone needs dev
  mode (local Edge), so this run used dev mode.
- "Lower `minimumCypherVersion` only in the served copy": the engine reads it from the manifest
  only, so only the manifest copy changed; the tarball stayed part A's, byte for byte.

## 13. Polish step 2: every question answered in its Needs you card (2026-11-28)

The owner picked the first way out of §12.4: the Needs you card answers every kind of question
itself, and "Answer in the session" (which opened the routine's hidden thread read-only, without
the question card) is gone for questions.

### 13.1 What the card does

Both clients run the composer question card's own model in the card, so the pages, picks, typed
answers and the comment rule are the composer's, and the answer is the same `RespondInput` the
composer sends:

| Question | Desktop card (`crates/ui/src/shell/bots/needs/question.rs`) | Phone card (`apps/ios/Cypher/Bots/Board/AskingQuestionForm.swift`) |
| --- | --- | --- |
| One question, one answer to pick | Each answer a button; a click answers | Each answer a glass button; a tap answers |
| ask_user's custom-response sentinel | "Write a different answer…" (pen, dashed): it answers with the sentinel, and the next stage asks for the text | "Write a custom answer": the same |
| Several answers to pick (incl. pi-ask-user's listed multi-select) | Toggle buttons with a checkbox, a check once picked; "Or write your own" field; Submit | Choices as glass capsules with a checkbox; "Write an answer"; Send answer |
| A typed answer | A field (Enter sends) and Submit, enabled once something is typed | A field and Send answer |
| The optional comment after a pick | "Your pick: …", the field, Skip and Send (blank is an answer, never a cancel) | "Your pick: …", the field, Skip / Send answer |
| A batch | "2 of 3", Back, Next; a single-choice page goes on at the click; one `RespondInput` with every answer | "2 of 3", Back, Next / Send answer |
| A permission prompt | Unchanged (its options weighed as before) | Unchanged (`PermissionPanel` embedded) |

- **Shared code.** Desktop: `composer::Wizard` gained `takes_typed`, `ready`, `submit` and
  `dismissed`, and `composer::respond_input_params` builds the `QueueCommand` params; the composer
  and the card both use them (`composer/wizard.rs`). iOS: the panel's page state moved out of
  `QuestionPanel`'s view into `QuestionFlow` (`Composer/QuestionPresentation.swift`), which
  `QuestionPanel` and `AskingQuestionForm` both run; both answer through
  `SessionStore.respondInput`.
- **Fix on the way.** `Wizard::ready` counted the chat draft on a pick-only page, so a batch's
  Next could go on with nothing picked while the composer held a draft; now only a page that owns
  the field counts its text (both surfaces).
- **State.** The desktop keeps one card state per asking chat and request
  (`BoardUi::questions`, pruned with the page's peeks); the phone makes its form per request
  (`.id(requestId)`). A question answered on another device leaves the card ("Nothing to answer
  right now", then the item leaves the page); the next stage of the same question is a new
  request and starts on its first page. An answer the host turned down shows "No longer waiting:
  …" from the ledger, as before (`command_outcome::answer_outcome`, `CommandOutcome.answer`).
- **Visual rules kept.** Desktop buttons are the card's own (`outline_button`, `quiet_button`,
  `primary_button`, one height); the phone's choices are `decisionControl(.capsule)` glass
  buttons (pinned at the one decision height by `DecisionButtonHeightTests`); marks are in ink,
  no accent.
- **Engine: no change.** The card reads the full question from the asking chat's transcript (the
  `Input` part carries the whole schema) and the engine's `RespondInput` has no rule about bot or
  routine threads (`host/doc_host/commands.rs` `execute_respond_input`); §12.2 item 4 already saw
  a routine's single-choice answer from the phone applied. What was missing was only the
  clients' card.
- **Demo.** `-demo-needs` adds a "Stand-up notes" routine run asking a batch (a multi-select, then
  a typed answer).

### 13.2 Verification

- cypher-ui 1293 passed, 1 ignored (1285 before): `needs::question` (6: single choice and the
  sentinel, multi-select, listed multi-select, free text, the comment step, a batch), the window
  test `a_routine_question_of_every_kind_is_answered_in_its_needs_you_card` (a workspace routine's
  thread asking: one pick, the comment sent and skipped, free text sent by Enter, two ticks then
  Submit, a batch with Back, answered elsewhere midway, the item leaving, "No longer waiting: …"
  from a rejected command), and `submit_reads_the_field_only_on_pages_that_own_it` in the composer.
- CypherTests: `AskingCardTests` (9: the same kinds, answered elsewhere, turned down),
  `DecisionButtonHeightTests` (the card's choice is the one height), `BoardModelTests` (the demo's
  batch). One full run (781 tests) failed only on a wrong fixture argument in the new test; the
  changed classes were rerun green (AskingCard, QuestionPanel, DecisionButtonHeight, BoardModel,
  BotDemo).
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` clean;
  `cargo test -p cypher-engine` lib 486, it 383 + 1 failure under load
  (`sync::local_first::headless_sign_out_closes_joined_edge_rooms_and_stops_daemon`, "headless
  IPC did not start" while an xcodebuild ran; passed alone; no engine code changed).
- swift-format lint `--strict` clean on the changed Swift files.
- Seen on the phone (demo, iPhone Air): the routine's batch card with its checkboxes and a
  disabled Next, two ticked with Next enabled, page 2 with the field, Back and a disabled Send
  answer; the standard demo's single-choice card unchanged. Not seen: the desktop card on screen
  (only the window test drove it), the phone's comment step, dark mode, large text.

## 14. Polish step 3: five fixes by their cause (2026-11-28)

On `cypher/runtime-refactor-polish` from `2849120f`, commit only. Each item names its cause, the
general mechanism that fixes it and its tests.

### 14.1 ask_user's freeform sentinel: one rule everywhere (§12.4)

- **Cause.** The sentinel (`✏️ Type custom response...`, `FREEFORM_SENTINEL` of
  `pi-runtime/tools/ask-user.ts`, the same on both runtimes) was recognised three ways: the
  desktop wizard by equality *or any label starting with the pencil*, the Needs you card and the
  phone by equality, the engine not at all. §13 had already fixed the cards' buttons. What still
  leaked was the engine: a picked sentinel counted as the owner's word for the permission check
  (`owner_words.rs`), and owner words and a plan's coordinator (`coordinate.rs`) listed it among
  the options. Transcripts (header-only chips) and pushes (no text) never show options.
- **Fix.** `cypher_proto::is_freeform_option` (exact, trimmed) and
  `UserInputQuestion::choices`/`offers_freeform`, pinned by
  `protocol/vectors/ask-user-options-v1.json` (a label that merely starts with the pencil is a
  real option). Every reader runs it: proto, the desktop wizard (so the composer card and the
  Needs you card), iOS `QuestionPresentation.isFreeformOption` (panel and card), the runtime's
  `ask_user` test (its sentinel is the vector's). Owner words drop the sentinel; the coordinator
  reads `options: a | b (or answer with text)`.
- **Tests.** `ask_user_options_vectors` (3), `the_freeform_sentinel_follows_the_shared_rule`
  (cypher-ui), `the_freeform_sentinel_is_not_the_owners_word`, the coordinator's
  `waits_quote_the_session_and_its_question`, `QuestionPanelTests` (vector), `ask-user.test.mjs`.

### 14.2 `/compact` with nothing to compact: a notice on both runtimes (§12.4)

- **Cause.** Pi's `compact` RPC throws `Nothing to compact (session too small)` (or `Already
  compacted`); the harness turned any error into `Done {errored}` (fresh run,
  `pi/session/setup.rs`) or a rejected prompt (parked run, `run.rs`), hence "harness protocol
  error … Run failed". Claude Code (probed live, SDK 0.3.321, `persistSession: false`): `/compact`
  on a chat with no messages answers with a never-streamed synthetic assistant message
  (`model: "<synthetic>"`, `local_command_run {command: "compact"}`, `local_command_outcome
  {kind: "failed"}`, text `Error: No messages to compact`) and a `result` success; the driver's
  mapper only read streamed text, so the chat showed nothing at all. A chat with one exchange
  compacts normally on Claude.
- **Fix.** One table-driven rule, `cypher_proto::is_compact_refusal` (Pi's two phrases and Claude
  Code's two, with their `compact: ` / `Error: ` prefixes), pinned by `notice-text-v1.json`
  `compactRefusal` and run by the proto test and the driver's mapper test. Both paths of the Pi
  harness emit the info notice `NOTHING_TO_COMPACT` ("Nothing to compact yet") and a completed
  turn with no text; the driver does the same for the synthetic refusal and says any other failed
  Claude Code local command as a warning notice (it was silent). Clients show it through the
  session row's notice, as "Context compacted".
- **Tests.** Harness `a_compact_with_nothing_to_compact_is_a_notice_not_a_failed_run`,
  `a_parked_compact_with_nothing_to_compact_is_a_notice_and_stays_parked` (fake Pi refuses);
  `notice_text_vectors::compact_refusal_vectors`; `agent-events-v1.json` row "Notice: /compact
  with nothing to compact" (driver mapper and the Rust decoder); mapper `compactRefusal` test.

### 14.3 The desktop model chip names its model without the picker

- **Cause.** The chip reads the harness list and model lists the picker loads eagerly on every
  render, but a load that failed stayed `Error` until the picker opened (the open drops error
  slots); the render loop never retried, to avoid an RPC storm. A load fails while the host is
  starting (its Runtime installing, Pi slow to list models), which is when step 5 saw it. A native
  chat had a second gap: the labels the chip falls back to are remembered by catalog id
  (`claude-bridge/<id>`), never by the Claude Code id its row names.
- **Fix.** `pickers/loads.rs` `CatalogRetries`: a failed list is tried again on its own after
  2 s, doubling to a minute, with a timer that wakes the render (cleared with the catalog on an
  owner or catalog change). A Pi load also remembers its labels under the native ids.
- **Tests.** `failed_catalog_loads_retry_on_their_own_with_a_growing_wait` (the wait and the
  per-slot bookkeeping). Not tested: the timer end to end (no engine in the picker tests).

### 14.4 A native Claude chat's picker lists every model

- **Cause.** Both clients restricted a committed chat to its own harness's rows
  (`harness_locked` → `descriptors.retain(effective)`; iOS `HarnessCatalog.chatModels` filtered
  to the subscription), and a `claude-code` chat's own rows are only the Claude group. The
  handoff itself already existed (`route_run` → `runtime_switch` hands a native chat to Pi when
  its row names a Pi model).
- **Fix.** A committed Claude chat lists the host's whole Pi catalog, like a Pi chat; its Claude
  rows keep their Claude Code ids (it stays native) and every other row is Pi's, whose pick writes
  `harness: pi` and the model to the chat row, so the next send hands off (runtimes.md §8). One
  rule on both clients: desktop `pickers::chat_pick` (with `listed_descriptors`, a provider tab
  of the catalog may be viewed, `pick_chat_model` writes both fields), iOS
  `HarnessCatalog.configPick`. `native-claude-models-v1.json` gains `picks`, `offered` (every
  row, as its pick writes it) and `groups`.
- **Tests.** cypher-ui `native_claude_model_vectors` (groups and every row of every group),
  `chat_pick_vectors`, `a_native_chat_picks_a_pi_model_from_its_picker` (tab, pick, the row and
  the run request say Pi); iOS `NativeClaudeModelsTests` (`testSharedVectors`, `testPickVectors`).
  Not tested: an end-to-end handoff after a picker pick (the engine's own handoff tests cover a
  run request naming a Pi model).

### 14.5 A blocked goal goes to Needs you (§7 item 13, §3.10 item 20)

- **Cause.** Needs you, the Worker's pushes and the attention counts all read one fact, the
  session row's `asking`; a blocked goal lived only in the doc's `meta.goal`, so only the goal
  strip showed it.
- **Fix.** The goal rides that same rule. `SessionAsk::for_goal`: a goal that `needs_owner()`
  (status `blocked`, whether `goal_blocked` or the engine's context-overflow stop; pauses, limits
  and usage stops stay in the strip) is an ask with request id `goal:<goal id>` and a `goal`
  (`GoalAsk {goalId, objective, reason}`). The engine derives it from the doc on every goal write
  (`flush_goal` → `sync_goal_ask`) and at boot (`recover_goals`); an open question comes first.
  So with no reader changed, a plan session's blocked goal is a Needs you item on both clients,
  the Worker pushes "input" for it (keyed on the request id), and the row reads awaiting input.
  The cards settle it with the goal strip's actions for a blocked goal (the `goal-strip-v1.json`
  rule): Clear (quiet), Edit (the field takes the objective; Save sends `edit`), Resume — or, with
  a typed answer, "Send and resume", the new `SetChatGoal {action: "answer", answer}`: the goal
  resumes and the answer is the owner's own next message (it carries the resumed goal's contract;
  no pi-goal resume prompt), after which the goal continues. Desktop `needs/goal.rs`, iOS
  `GoalNeedsCard` (in `AskingCard`, so the item card and the Asking page); rows read "Goal
  blocked" with a flag; buttons at the card's one height, neutral ink. A plan's coordinator reads
  such a session as `GoalBlocked` (the owner's to settle), not as a finished run, and
  `answer_session` says so.
- **Old clients and hosts.** Shipped clients see an open question whose card has nothing to
  answer ("Nothing to answer right now") and still get the push; an older host never writes it.
  An ordinary chat (not run by a workspace) has no Needs you page: its blocked goal reads as
  awaiting input in the sidebar and on the phone and pushes "input"; the strip settles it.
- **Tests.** `goal_ask_vectors` (goal-strip `needsYou`), plan-asks-v1 case "a blocked goal in the
  step session" (Rust, iOS, Worker); engine it `a_blocked_goal_asks_the_owner_and_an_answer_resumes_it`
  (both runtimes: the row's ask, the answer as the owner's message with the contract, no resume
  prompt, the ask gone), `a_blocked_goal_still_asks_after_a_restart`, coordinator
  `a_blocked_goal_waits_on_the_owner`; cypher-ui `needs::goal` (3) and the window test
  `a_blocked_goal_is_settled_in_its_needs_you_card`; iOS `GoalNeedsCardTests` (4),
  `BoardModelTests` (the demo's row). `-demo-needs` adds a plan session with a blocked goal.

### 14.6 Verification

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` clean.
- `cargo test -p cypher-ui -p cypher-engine -p cypher-harness -p cypher-proto -p cypher-doc
  --no-fail-fast`, all green in one run: cypher-ui 1301 (1 ignored); engine lib 488, it 386 (2
  ignored each; no sandbox-only failures this time); harness 111 + 19 + 6 + 68 + 1; proto 134
  plus its vector files; doc 136 + 2 + 4.
- `npm --prefix pi-runtime test` 619; `scripts/check.sh runtime` green.
- apps/edge unit tests (vitest) 367 on a scratch copy with the main checkout's `node_modules`
  (the Worker runs the changed plan-asks vector; no Worker code changed).
- CypherTests 787, 0 failures (one full run, iPhone Air `331FA3F3…`); swift-format lint
  `--strict` clean on the changed Swift files; `check-doc-links.py` clean.
- Seen on screen (demo, iPhone Air, `ScreenshotRigUITests`): the blocked goal's card on its page
  (flag, objective, "Blocked: …", the field, Clear goal / Edit goal / Resume at one height) and
  the Needs you count including it. Not seen: the desktop card (window test only), a live goal
  blocked by a real model, the phone's push, the picker and chip on a running desktop.
- Left open: the iOS page of a goal item is still titled "Asking".

## 15. Polish step 4 verification (2026-11-29)

Final gates and a live check of steps 2 and 3 on `cypher/runtime-refactor-polish` from
`2c849b88`, commit only. Shots and the release-check output:
`~/.cypher-development/runtime-polish/shots/` (`d*` desktop; `small/` are resized copies).

### 15.1 Gates

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` clean.
- `cargo test --workspace --no-fail-fast`: 50 binaries, 2938 passed, 11 ignored, 2 failed under
  load, both green when rerun alone: `cypher-update`
  `auth_rotation_does_not_poll_releases_but_recovery_still_retries` (timeout) and engine it
  `sync::local_first::headless_sign_out_closes_joined_edge_rooms_and_stops_daemon` ("headless
  IPC did not start", as in §13.2). Per crate: cypher-ui 1301, engine lib 488, engine it 385 + 1,
  doc 136, proto 134, harness 111 + 19 + 68, sync 72. Outside the sandbox: engine it
  `repos::repos_diffs_terminals` 25 passed and `sync::` (incl. `device_routing`) 50 passed.
- `npm --prefix pi-runtime test` 619; `scripts/check.sh runtime` green (619 + 7).
- `scripts/package-pi-runtime.sh` (Node 24.19.0, outside the sandbox): 30 `node --test`
  invocations, 452 passed, 0 failed/skipped/todo.
- `release.py validate-runtime` on that package, as `release-pi-runtime.yml` runs it, with
  `PLATFORMS` narrowed to `macos-arm64` (this Mac builds one platform): "validate-runtime
  complete: Runtime 1.5.2.6" (`a3-validate-runtime.txt`).
- apps/edge (scratch copy, the main checkout's `node_modules`): typecheck clean, vitest unit 367,
  workerd 114.
- swift-format lint `--strict` over Cypher, CypherTests, CypherUITests clean; CypherTests 787, 0
  failures (iPhone Air `331FA3F3…`).
- `check-doc-links.py` clean; `scripts/ci/test_release.py` 73 OK.

### 15.2 Live check

Private dev instance `runtime-polish` in **dev** mode, real Pi harness, the package above served
locally (manifest copy with `minimumCypherVersion` 0.4.10 for the 0.4.10 dev build) and installed
by `InstallPi`; Pi chats on a scripted mock provider, Claude chats on the owner's subscription.
Its own local Edge on **27641**: 27640 was held by another session's Edge. The instance, its
data, the Edge state and the smoke transcripts were deleted afterwards.

| Item | Result |
| --- | --- |
| Needs you card: multi-select, free text, batch (desktop) | **Seen.** Three project routines asking through `ask_user`: ticks Apple + Mango then Submit → the model got "Apple, Mango" (`d04-needs-multi`, `d05-multi-ticked`, `d06-multi-sent`); "Lisbon" typed, Enter → "Lisbon" (`d07`, `d08`); the batch's three stages (macOS + iOS; "Aurora"; Today) → "macOS, iOS / Aurora / Today" (`d09`–`d14`). |
| Same from the iOS simulator | **Not reached** (time). The CypherDev bundle and the rig were built and installed on `331FA3F3`; the rig now passes `CYPHER_DEV_EDGE_URL` on (commit below). |
| No literal "✏️ Type custom response…" | **Seen**: multi-select shows "Or write your own" (`d04`), single choice "Write a different answer…" (`d13`). |
| `/compact` on tiny chats | **Seen** (rows): Pi and Claude both end idle with the info notice "Nothing to compact yet", no failed run; the Claude transcript shows only the `/compact` row (`d17-compact-cc`). The notice itself was not captured on screen. |
| Model chip on a fresh UI start | **Seen**: after `restart-ui`, "Mock LM 1" (`d23-fresh-ui`) and "Claude Sonnet 5.5 1M" (`d24-fresh-chip-claude`) without opening the picker. |
| Native picker lists every model; non-Claude pick hands off | **Seen**: Claude tab + the mocklm tab in a native chat's picker (`d19`, `d20`); picking Mock LM 1 and sending → the row says `harness: pi`, `runtime: pi`, notice "Continued on Pi from the earlier conversation", the mock answered with the earlier conversation (`d21`, `d22`, `d23`). |
| Blocked `/goal` in Needs you | **Partly seen.** `SetChatGoal start` on a routine's session; the mock called `goal_blocked`; the row's ask was `goal:<id>` with objective and reason; `SetChatGoal answer` resumed it and the answer led to `goal_complete`. **Not** in Needs you: that routine's run had ended, and `BotRecords::needs_you` lists a routine's session only while its run is Running (plan sessions always) — the sidebar showed it awaiting input. Card buttons: tested only (window test of §14.6). |
| Release check on the packaged manifest | **Seen** (`a3-validate-runtime.txt`). |

### 15.3 Found

- Pi workspace routine *threads* (routines without a project) have no `ask_user`
  (`OWNER_CHAT_TOOLS`): the mock's call failed "Tool ask_user not found". Project routine sessions
  have it. §12.2 item 4 saw a Claude routine thread ask, so the runtimes differ here.
- A `QueueCommand run` with prompt `/goal …` sent over RPC to a finished routine session left no
  trace in the engine log and started no goal; `SetChatGoal start` worked. Not investigated.
- After a batch stage is answered the Needs you panel slides shut (PR #68's rule) although the
  next stage arrives as a new item a moment later; the owner reopens it per stage.
- `pi-runtime/release.json` is still 1.5.2.6, the version already published (`pi-runtime-v1.5.2.6`):
  the next Runtime release needs a new version.

## 16. Polish2 step 1: the four §15.3 finds, by their cause (2026-11-29)

On `cypher/runtime-refactor-polish2` from `6d286a90`, commit only. No pi-runtime and no
apps/edge code changed (the Edge reads the changed shared vector).

### 16.1 A blocked goal stays in Needs you after its run ended

- **Cause.** `BotRecords::needs_you` listed a routine's session only while its last run was
  `Running` (and only that run's session). The filter dates from when only a question could
  ask, and a question can't outlive its run; since §14.5 a blocked goal asks too, and it
  stays blocked after the goal stopped the run. Plans already listed their sessions "whatever
  the work did since". The iPhone's twin (`BotRecords.needsYou`) had the same filter. The
  Worker never had it: it pushes for a routine thread's or routine session's row by its chat
  marker and the row's `asking` (`askingThreadOf`, `questionOf`), not by the run.
- **Fix.** One rule for every session the workspace runs: listed while it asks (the
  plan-question rule: its row's `asking`, a child's question), whatever its run did.
  `BotRoutine::session_ids` (Rust) / `BotRoutine.sessionIds` (iOS): the last run's session,
  the standing thread and the latest Run now's, each once. Settled (answered, cleared,
  resumed) the host drops the row's ask and the item leaves; nothing else changed in the
  cards (Clear / Edit / Resume / Send and resume as in §14.5).
- **Tests.** `protocol/vectors/plan-asks-v1.json` gained `routines` and four cases (a goal
  blocked after the run ended, a standing thread still blocked after a Run now in a fresh
  session, settled, another workspace's routine), run by Rust, iOS and (sessions) the Worker;
  proto `a_routine_session_needs_the_owner_while_it_asks_whatever_its_run_did` (was "only
  while the run is waiting"); engine it
  `turns::goals::a_routine_sessions_blocked_goal_stays_in_needs_you_until_settled` (Pi answered,
  Claude cleared); cypher-ui `a_routine_goal_blocked_after_its_run_ended_stays_in_needs_you`;
  iOS `BotModelTests.testRoutineApprovalsAppearInNeedsYouWhileWaiting`.
  `routines::stopping_a_routine_waiting_for_approval_retires_its_question` now passes the real
  asking predicate (it relied on the filter with `|_| true`).

### 16.2 `/goal` through `QueueCommand` on a routine's session

- **Cause.** Dispatch ran `bots::refuse_widening_command` before an engine command, and that
  rule keyed on the marker's *origin*: every `routine` origin chat refused every slash
  command. A project routine's session has origin `routine`, but it is not a bot thread
  (`BotChat::is_bot_thread`: it runs as a plain session, with no allowlist to widen), which
  every other check reads: `goal_refusal` allows goals there, so `SetChatGoal start` worked.
  The refusal came back as an `Err`, so the command was resolved `Rejected` with no
  transcript entry and no log line (only question and stop outcomes are logged), which is
  why §15.3 saw nothing over RPC.
- **Fix.** `refuse_widening_command` applies to bot threads only (`is_bot_thread`, the
  composer's `in_bot_chat` rule too): a routine's session runs every command, `/goal`
  included. And a refused *engine* command is the engine's answer like any other
  (`Route::Unavailable` with the refusal): the transcript shows the command and why, on every
  client, instead of a rejected send (desktop's failed row with Retry, nothing over RPC).
  Runtime commands refused in a bot thread stay rejected sends.
- **Tests.** The goals test above sends `/goal` with the `QueueCommand` RPC (fails without
  the fix: the goal never starts); `goal_in_a_routine_thread_is_refused_visibly` (a
  workspace routine's own thread: the command and "Slash commands aren't available in this
  workspace thread." in the transcript, no turn); `agents::a_bot_chat_refuses_commands_that_widen_its_tools`
  now expects `/goal` answered ("/goal isn't available in a workspace chat.") and
  `/orchestrate` still rejected; profile unit `slash_commands_follow_the_origin` covers a
  routine session.

### 16.3 `ask_user` in a Pi routine thread

- **Cause.** `ask_user` sat in `OWNER_CHAT_TOOLS`, the tools only the workspace chat gets
  (web, MCP), so a routine thread's allowlist (`bots::profile::tools_for`, Pi `--tools`)
  had none, although its questions wait for the owner in Needs you (`is_unattended` is
  false for it). A project routine's session is a plain session (every tool), and a Claude
  workspace thread gets no allowlist at all (see 16.5), hence the difference.
- **Fix.** `ask_user` follows its own rule, `bots::profile::may_ask_owner`: a thread whose
  questions reach the owner (the workspace chat; a routine's thread) has it, an
  orchestration thread (unattended, `unattended_thread`, the same predicate
  `is_unattended` reads) and a peer's don't. `OWNER_CHAT_TOOLS` is the four web/MCP tools.
- **Tests.** routines it `a_routine_thread_may_ask_its_owner` (a real workspace routine run:
  its Pi env names `ask_user`; an orchestration thread's doesn't); profile unit
  `only_the_owners_own_chat_gets_a_sessions_tools` (routine thread asks; work, peer, topic
  don't).

### 16.4 The Needs you panel between a question's stages

- **Cause.** pi-ask-user's flow (ours since §10) asks each stage as a new request: a batch's
  `(i/n)` questions, the comment after a pick, the answer after "Write a different
  answer…". The session opens the next one only once the answer lands, so for a moment the
  page is empty, and PR #68's rule (`close_needs_when_done`: shut once the page's last item
  is decided and gone) fired. Nothing can tell the last stage from the others ahead of time
  (the comment stage depends on settings the client never sees).
- **Fix.** An answered question is not the page's last decision until its session has had
  `FOLLOW_UP_GRACE` (2 s) to ask again. Desktop: answering on the page notes a follow-up
  (`note_question_answered`); the page empty after it waits out the grace (drawn blank, not
  "You're all caught up") and looks again on a timer; a new item resets it; record decisions
  shut at once as before. iPhone (`NeedsFollowUp`, same 2 s): the Needs you page's cards
  report an answer (`needsQuestionAnswered`), and the page holds its "Nothing needs you"
  state for the grace, so the next stage's card takes the place of the answered one.
- **Tests.** cypher-ui `the_needs_you_panel_waits_for_a_questions_next_stage` (stage 1
  answered → empty → open; stage 2 arrives → open; last stage → open within the grace, shut
  after; fails without the fix); iOS `testNeedsFollowUpHoldsAnEmptyPageForTheNextStage`.

### 16.5 Seen, not fixed

- A workspace thread on the native Claude runtime gets no tool allowlist:
  `ClaudeHarness::start_config` sets `tools` only for a child's profile, so a bot profile
  runs with every built-in and Cypher tool (its read-only level still applies). Pi threads
  run with `tools_for`. The bot allowlist should reach the driver as a child's does.
  Fixed in §18.2.

### 16.6 Verification

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` clean.
- `cargo test -p cypher-ui -p cypher-engine -p cypher-harness -p cypher-proto -p cypher-doc
  --no-fail-fast`: cypher-ui 1331 (1 ignored); engine lib 505 (2 ignored); engine it 401 + 9
  that need what the sandbox withholds (ptys, loopback HTTP); outside it,
  `repos::repos_diffs_terminals` and `sync::` 74 passed + 1 load flake
  (`sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile`,
  passes alone); harness 115 + 19 + 6 + 68 + 1; proto 140 plus its vector files; doc 138 + 2
  + 4.
- CypherTests 820, 0 failures (iPhone 17 `2D944534…`); swift-format lint `--strict` clean on
  the changed Swift files.
- apps/edge vitest unit 367 on a scratch copy (the Worker runs the changed plan-asks vector).
- Not run: pi-runtime (unchanged), the live check (step 2).

## 17. Polish2 live check (2026-11-29)

Step 2 on `cypher/runtime-refactor-polish2` at `7b488597`, commit only. Private dev instance
`runtime-polish2` in **dev** mode with its own local Edge on 27641 (`wrangler dev
--persist-to` a scratch dir; `CYPHER_DEV_EDGE_URL` for the engine and, through the rig, the
simulator). The step-4 Runtime package no longer matched `pi-runtime/` (permission card
commits), so the branch was repackaged (30 `node --test` invocations, 452 passed) and served
locally with `minimumCypherVersion` lowered in the served copy only; the engine's own
`InstallPi` installed it. Pi routines ran on the scripted mock provider, the Claude chat on the
owner's subscription (Haiku, native runtime). iOS: the CypherDev bundle on iPhone 17
`2D944534…`, driven by `ScreenshotRigUITests`. Shots: `~/.cypher-development/runtime-polish2/shots/`
(`d*` desktop, `i*` iOS; `.txt` are rig element dumps); answers checked in the mock's request
log (the tool result the model received).

| Item | Result |
| --- | --- |
| 1. iOS Needs you answers a routine's questions | **Seen.** Three project routines asking through `ask_user`. Multi-select: Apple + Mango ticked, Send answer → the model got "Apple, Mango" (`i01`–`i04`). Free text: "Lisbon" typed, sent → "Lisbon" (`i05`, `i06`). Batch: macOS + iOS / "Aurora" / Today → "1. … → macOS, iOS 2. … → Aurora 3. … → Today" (`i07`–`i14`); the routine's result card shows the model's reply with the three answers (`i19`). |
| 2. Blocked goal outlives its run, Resume from each client | **Seen.** Two routine sessions, finished, then `/goal MOCKBLOCK …`; the mock called `goal_blocked`, the run ended (`status: idle`, row `asking` = `goal:<id>`). Both stayed in Needs you on desktop (`d07`, `d09`) and iOS (`i15`). Resume on the desktop card → `Goal complete`, item gone (`d10`, `d11`); Resume on the iOS card → `Goal complete`, "Nothing needs you" (`i16`–`i18`); desktop's Needs you empty after both (`d12`). |
| 3. Batch panel stays open between stages | **Seen** on both. Desktop: stage 1 submitted → stage 2 in the open panel (`d14`–`d16`), stage 2 → stage 3 (`d17`, `d18`), last stage → panel drawn blank for the grace, then shut (`d19`, `d20`); the model got "Linux / Borealis / Monday". iOS: the answered card shows "Sending…", the next stage replaces it in the open sheet (`i08`–`i11`); after the last stage a blank sheet for the grace, then "Nothing needs you" (`i12`–`i14`). |
| 4a. `/goal` on a finished routine | **Seen** both ways: typed in the session's composer (`d05`, `d06`: "Goal started: …", Steer "Goal: start") and sent with `QueueCommand` over RPC (row: goal started, then blocked). |
| 4b. Pi workspace routine thread (no project) calls `ask_user` | **Seen.** Its request to the model listed `ask_user` among the thread's tools; the question reached Needs you (`d21`, `d22`); Teal clicked → the model got "Teal" (`d23`). |
| 5. `/compact` "Nothing to compact yet" notice | **Seen** on screen: Pi chat (typed in the composer, `d28`) and native Claude chat (Haiku, `d29`), both above the composer; on iOS in the session's status strip (`i21`; iOS shows a notice for 90 s, so `i20`, taken later, has none). |

### 17.1 Found

- A session whose goal is blocked after its run ended shows **Stop** in its composer on the
  desktop (`d08`): the composer's `run_live` reads `effective_indicator`, which answers
  `AwaitingInput` for any row `asking`, and since §14.5 a blocked goal sets `asking` on an
  idle session. Typing turns the button into Steer, which the engine runs as a new turn on an
  idle chat (as `answer_goal` itself does), so an answer still goes through; only the empty
  button is misleading. Not fixed (outside items 1–5; the indicator is shared by the sidebar
  dot, which should stay "awaiting"). The iPhone's composer was not looked at for this.
  Fixed in §18.1.
- The simulator's CypherDev app still held a workspace ("Card desk") and five sessions from an
  earlier live check on another Edge; once connected it synced them into this instance's
  Edge and engine ("administrator's Mac mini is offline"). Harmless here; a live check that
  reuses a simulator should expect them.

### 17.2 Left behind

- Shots, logs, helper scripts and the Runtime package (`package/`, 206 MB) under
  `~/.cypher-development/runtime-polish2/`. The instance's data, the Edge state, the smoke
  project, its Claude transcript folder and the workspace/chats (deleted through the engine,
  so the simulator's cache dropped them too, `i22`) are gone; the simulator stays booted, as
  found.

## 18. Final fixes (2026-11-29)

On `cypher/runtime-refactor-final` from `fc15f1de`, commit only: the two finds of §17.1 and
§16.5, by their cause.

### 18.1 The composer's Stop follows a live run

- **Cause.** The desktop composer took its run state from the chat's dot:
  `Composer::run_live` was `indicator_for` ∈ {Working, AwaitingInput}, and
  `effective_indicator` answers `AwaitingInput` for any row whose `asking` is set. That was
  right while only a question could ask (a question lives inside its run), but since §14.5 a
  blocked goal asks too, and it outlives the run it stopped (§16.1): an idle session showed
  Stop (polish2 `d08`), Steer once text was typed, a busy context ring, and its transcript's
  Fork / Restart said "wait for the chat to finish". The same dot-for-run read sat in the
  context ring (`composer/render.rs`) and the fork / rewind gates (`transcript/render.rs`); a
  question its run died under (row idle or stale, `asking` kept) hit it as well.
  The iPhone's composer took `runLive` from `effectiveStatus == .working`, the same
  ask-overridden status read the other way round: an idle blocked goal did show Send there,
  but a live run whose row carries an ask (a turn still running while its goal blocks, a
  question answered here whose run hasn't resumed yet) showed Send instead of Stop, and the
  compact gauge and fork / restart gates read the blocked goal as busy, as on the desktop.
- **Fix.** Two facts, read where each belongs. *Is a run live* is the row's run status:
  `cypher_proto::view::run_live` — status Working or AwaitingInput (a live `ask_user` or
  permission prompt mid-turn) and the row fresh (45 s); `asking` doesn't count.
  `AppState::run_live` adds a send in flight. The composer's Send / Steer / Stop
  (`Composer::run_live`, so `button_mode`, `on_submit`, `send_aside`, `compact_context`), the
  context ring's busy state and the transcript's fork / rewind gates read it. *Waits on the
  owner* stays `effective_indicator` / `effectiveStatus`, unchanged: the sidebar dot, badges,
  Needs you and the Worker still read a blocked goal as awaiting input. iOS mirrors it with
  `sessionRunLive` (`Models/Entities.swift`), read by `SessionView.runLive(chat:)` for the
  composer's `runLive`, shortcut sends (steer or run), and the fork / restart gates, and by
  `ComposerView.compactAvailability`. So an idle chat whose goal is blocked shows Send; an
  empty submit does nothing; a typed answer goes out as an ordinary Run (before: a Steer the
  engine turned into a new turn), and the goal stays the cards' and strip's to settle ("Send
  and resume" is still the way to answer *and* resume). A live run waiting on its own question
  keeps Stop and Steer. The side chat's composer (`SideChatSheet`, `store.status == .working`;
  a side chat's row never asks) is unchanged.
- **Tests.** cypher-ui `state::tests::a_run_is_live_by_its_status_not_by_what_waits_on_the_owner`
  (table: dot and run for idle / stale / live rows with a goal ask, a question, none; a send
  in flight), `composer::send::tests::an_idle_session_with_a_blocked_goal_sends_rather_than_stops`
  (button Send, empty submit queues nothing, typed text queues a `run` with the prompt, no
  steer mark), `a_live_run_still_shows_stop` (Stop, Steer queues a `steer`),
  `a_live_run_waiting_on_a_question_still_shows_stop` (Stop queues an `interrupt`; a working
  row with a goal ask keeps Stop; a stale question row shows Send) — the composer tests drive a
  real `Composer` over an engine whose `QueueCommand` is recorded. With the old
  `run_live` the blocked-goal and the stale-question cases fail (Stop instead of Send). iOS
  `ComposerRunStateTests` (3): with the old rule the idle blocked goal already passed, while a
  working row with a goal ask and a live question row failed (Send instead of Stop / Steer).
- **Verification.** `cargo fmt --check` and `cargo clippy -p cypher-proto -p cypher-ui
  --all-targets -D warnings` clean (the workspace-wide run waited on 18.2's work in progress
  in the shared worktree; step 2 runs it from clean); `cargo test -p cypher-ui -p cypher-proto`
  cypher-ui 1335 (1 ignored), proto 140 plus its 11 vector files (31). CypherTests 823, 0
  failures (iPhone 17 `2D944534…`); swift-format lint `--strict` clean on the changed Swift
  files. Not seen on screen (step 2's live check).

### 18.2 Claude workspace threads get the thread's allowlist

- **Cause.** The tool list of a locked-down run reached only Pi. `pi::spawn::profile_launch`
  turned a bot profile (and a memory pass) into `--tools` and `--no-mcp`, but
  `ClaudeHarness::start_config` set the driver's `tools` only for a child's profile and
  always passed the owner's MCP servers. So on the native Claude runtime every workspace
  thread (the workspace's chat and its topics, a topic's close pass, routine, orchestration
  and peer threads) and a native source's memory pass started with `tools: null`: every
  built-in (`Read`, `Glob`, `WebSearch`, `WebFetch`, `TodoWrite`, `Artifact`), every Cypher tool
  (`bash`, `write`, the goal and subagent tools, `ask_user`) and the owner's MCP servers.
  Only its read-only level held it back. The driver already restricted both its built-ins and
  its Cypher tools to a `tools` list; nothing sent one.
- **Fix.** One rule, `cypher_harness::pi::locked_tools(profile)`, used by both runtimes: a
  `Bot` or `Memory` profile runs with exactly its list (an empty one included), plus
  `request_permission` beside file tools, and reaches MCP only when the list names `codemode`
  or `tool_search`; `Root` and `Child` return `None`. Pi passes it as `--tools` (and
  `--no-mcp`), as before. The Claude harness passes the same list through the one Pi→Claude
  mapping children already use, `claude::wire::claude_tool_names` (§4, D3): `read` → `Read`,
  `find` → `Glob`, `web_search` → `WebSearch`, `url_context` → `WebFetch` (new: Pi's page
  reader is CC's `WebFetch`, §1.3), `todo` → `TodoWrite`, every other name →
  `mcp__cypher__<name>`. Without MCP it sends no `mcpServers`. The list itself is still only
  the engine's `bots::profile::tools_for` table, and no rule depends on the runtime or the
  thread kind. A project routine's session (`is_bot_thread` false) and a plain chat have no
  profile list, so they keep every tool on both runtimes. The driver needed no code change
  (only comments): it already filters `BUILTIN_TOOLS` and its Cypher tools by `tools`. Pi's
  `tool_search` maps to `mcp__cypher__tool_search`, which the driver doesn't offer, so it
  drops out (on Claude the owner's MCP tools are offered directly).
- **What each thread gets** (a new workspace: *Work directly* and *Coordinate*), the same on
  both runtimes:

  | Thread | Tools (Pi names) | MCP |
  | --- | --- | --- |
  | Workspace chat, a topic | the 6 read tools, `memory`/`search_history`/`read_history`, `bash read write edit grep find ls request_permission`, `propose_plan list_work get_work stop_work`, the 4 routine tools, the 3 shortcut tools, `list_activity`, `list_connections ask_bot`, `codemode tool_search web_search url_context`, `ask_user`, `record_decision list_decisions` (38) | yes |
  | Routine thread | read tools, memory tools, `list_routines list_activity ask_user` (12) | no |
  | Orchestration (plan) thread | read tools, memory tools, the 8 direct tools, `list_work get_work create_worktree start_session wait_for_session answer_session steer_session stop_session update_step finish_work`, `list_routines list_activity`, `list_connections ask_bot` (31) | no |
  | Peer thread | the 6 read tools | no |
  | Project routine session | every tool (no list) | the owner's |

- **Tests.** engine it `bots::thread_tools::a_workspace_thread_starts_with_the_same_tools_on_claude_as_on_pi`:
  a real engine with a recording Pi and the real Claude harness on the scripted driver
  (`crates/harness/tests/fixtures/fake-claude-driver.sh`) runs a Pi twin and a Claude twin of
  each kind. For each kind it checks that Pi's `--tools` (built by the real Pi harness from the
  run's host context) is the table above, that the driver's `start` `tools` is
  `claude_tool_names` of it, that the owner's MCP server is present exactly when Pi connects
  MCP, and that the bot tools module is loaded exactly for the bot threads. It fails without
  the fix (`tools: None` on Claude). harness `claude::a_bot_threads_allowlist_is_its_whole_set_on_the_driver_as_on_pi`
  (four profiles through Pi's argv and the driver's wire: file, web and scripts tools mapped,
  an empty list, a memory pass; fails without the fix), and `per_chat_env_and_start_config`
  now pins a bot run's `tools` and empty `mcpServers`. pi-runtime `driver.test.mjs` "a
  workspace thread's tools … an empty list included" (no built-in left out by the list, an
  empty list leaves none).
- **Verification.** `cargo fmt --all --check` and `cargo clippy --workspace --all-targets
  -- -D warnings` clean. `cargo test -p cypher-engine -p cypher-harness -p cypher-proto
  --no-fail-fast`: engine lib 505 (2 ignored); engine it 403 passed (3 ignored), and 8 that
  fail only in the sandbox: no pty (`repos::repos_diffs_terminals` ×4,
  `sync::device_routing::terminal_stream_proxies_over_the_relay`), no file watching
  (`diff_sync_publishes_and_updates_chat_branch`), no loopback HTTP / WebSocket
  (`sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile`,
  `turns::crash_outbox_recovery::sigkill_recovers_journal_and_unacked_outbox`). Harness 115 +
  20 + 6 + 68 + 1; proto 140 plus its vector files. `npm --prefix pi-runtime test` 644
  passed. Not run: the live check (step 2).
- **Seen, not fixed.** A child's profile with an *empty* `tools` differs between the runtimes:
  Pi passes `--tools send_message,read_inbox,reply_message` (only the messaging trio), and
  Claude passes no list (every tool). Not a workspace thread, so out of scope here. Both
  runtimes also put the subagent delegation section in a workspace thread's prompt
  (`delegationSection`), though no workspace thread's list has `subagent`.
