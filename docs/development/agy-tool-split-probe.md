# Antigravity tool split — probe findings (step 1 of 2)

Date: 2026-12-11, agy 1.5.25 (Homebrew), free tier, model `gemini-4-hydrogen` at thought level low.
Branch `cypher/agy-tool-split` (from `cypher/agy-update-steps` @ `5f11b72f`). Commit only.

## Verdicts

| Question | Verdict | One-line reason |
|---|---|---|
| **Whitelist** (custom agent `tools:` as the way to turn agy's built-ins off) | **NO-GO** (as the whole design) | It does remove every unlisted built-in (seen), **but it also removes every MCP tool**: under any `tools:` list the model gets no client MCP tool, and no way to list one was found in 6 tries. Cypher's bash, subagents, memory, history, goal and request_permission tools would be unreachable. |
| **bash instead of run_command** | **GO**, via the PreToolUse hook, not via the whitelist | With the default toolset plus Cypher's MCP `bash`, and the plugin hook denying `run_command` with a reason, the model switched to MCP bash after one denied call and did all 3 tasks (seen). |

What step 2 should build instead is under [Recommendations](#recommendations-for-step-2).

## Method

- A throwaway ACP client (`scripts/agy-probe/tool-split/probe.mjs`) runs the owner's **unmodified** `agy acp [--agent X]`
  in tiny scratch git repos (outside every Cypher repo), records every ACP frame (`wire.jsonl`), the agy log
  (`--log-file`), the PreToolUse hook input (`hook.jsonl`, via a throwaway plugin `cypher-agy-probe`) and the MCP traffic of
  a tiny stdio MCP server (`mcp-bash.mjs`) that offers one Pi-like `bash` tool (Pi's description; `command`, `timeout`).
  Permission requests are answered `allow_once`. CYPHER_*/PI_* env is stripped before starting agy.
- Custom agents were written as **workspace agents** in `<ws>/.agents/agents/<name>.md` (agy finds them; seen). The
  plugin questions used the throwaway plugin with `agents/cyp.md`; `cypher-antigravity` was never touched.
- Tool lists come from (a) **agy's registry errors**: an agent whose `tools:` contains an unknown name fails every
  prompt with `failed to construct executor: … unknown component: tool "<x>" not found in registry` **before the model
  is called** (no tokens), and retired names log `Tool "<x>" is deprecated and has no effect` — an authoritative,
  free oracle; (b) asking the model to list its tools with parameter names (no ACP frame or log line lists the tools;
  `agy.log` was checked); (c) provoking removed tools; (d) `rawInput` in ACP frames and `toolCall.args` in hook input.
- **Prompts used: 22** model-reaching prompts (budget ≈ 20; the 2 over went to the decisive hook-deny task run). Another
  ~17 prompts were rejected by agy before the model (registry errors / conflict errors) and cost nothing.
- Artifacts (not committed; contain session ids and local paths): the scratchpad `probe/out/*` of this session.

"Seen" below means observed in this probe's frames or logs; "inferred" means from strings/changelog/docs only.

## Every agy built-in tool seen

Default agent = `agy acp` without `--agent`. Whitelist = a custom agent with
`tools: [read_file, write_file, edit_file, search_web, ask_question, update_steps, update_focus, generate_image, finish]`.
Fixture: `pi-runtime/agy-driver/fixtures/agy-1.5.25-tools.json`.

| Tool | Args (as the model sees them / rawInput) | Default agent | Under whitelist | Registry | Evidence |
|---|---|---|---|---|---|
| read_file | ByteOffset, EndLine, Path, StartLine | on | kept (listed) | ok | listing ×6 |
| view_file | = read_file | — | — | alias: listing both → `tool name conflict: multiple tools resolved with name "read_file"` | p3 first run |
| write_file | Append, ArtifactMetadata, Content, Overwrite, Path | on | kept | ok | listing |
| edit_file | ArtifactMetadata, Edits, Path, Replacement, Target | on | kept | ok | listing |
| search_web | domain, query | on | kept | ok | listing |
| ask_question | questions[{question, options[], is_multi_select}] | on | kept | ok | rawInput + hook args |
| update_steps | steps | on | kept | ok | listing (shape in `agy-update-steps.md`) |
| update_focus | focus | **off** | kept (listed) | ok | listing (whitelist only) |
| generate_image | AspectRatio, ImageName, ImagePaths, Prompt | **off** | kept (listed) | ok | rawInput `{"AspectRatio":"1:1","ImageName":"red-square","Prompt":"…"}` |
| finish | (none) | **off** | kept (listed) | ok | listing |
| run_command | CommandLine, IsDaemon, NotificationTimeoutSeconds, WaitMsBeforeAsync, toolSummary | on | **removed** | ok | listing; PROVOKE `ls` → "NO TOOL" |
| manage_task | Action, Input, TaskId | on | **NOT removed** (also with `excludeDefaultComponents: true`) | ok | listing; PROVOKE used it (`{"Action":"list"}`) |
| define_subagent | Description, EnableMCPTools, EnableSubagentTools, EnableWriteTools, Name, SystemPrompt | on | removed | ok | listing; PROVOKE "NO TOOL" |
| invoke_subagent | Model, Prompt, Role, TypeName, Workspace | on | removed | ok | listing; PROVOKE "NO TOOL" |
| manage_subagents | Action, ConversationIds | on | removed | ok | listing |
| send_message | Message, Recipient | on | removed | ok | listing |
| schedule | CronExpression, DurationSeconds, ExactTiming, IsDaemon, MaxIterations, Prompt, TimerCondition | on | removed | ok | listing; PROVOKE "NO TOOL" |
| run_workflow | Args, Cwd, Description, Script, ScriptPath, WaitMsBeforeAsync | on (**not in the brief**) | removed | ok | listing |
| swarm | action, all, brief, fork, model, n, name, tasks, title, workspace | on (**not in the brief**) | removed | **unknown in registry** (added some other way) | listing |
| list_resources | ServerName | on when the session has MCP servers | **NOT removed** | unknown in registry | listing |
| read_resource | ServerName, Uri | on when the session has MCP servers | **NOT removed** | unknown in registry | listing |
| mcp_&lt;server&gt;_&lt;tool&gt; | the tool's own schema + `toolSummary` | on (eager, see below) | **removed — no way to list it** | `mcp_cyprobe_bash`, `mcp(cyprobe/bash)`, `cyprobe/bash`, `mcp` all unknown | listing; p4 runs |
| call_mcp_tool | — | not seen (server was eager) | — | **unknown in registry** | p2-reg |
| ask_permission | — | not seen | — | deprecated, "has no effect" | p2-reg |
| ask_custom_permission, search_marketplace, list_plugin_accounts, command_status, send_command_input | — | not seen | not listed | ok (name accepted; what it yields not checked) | p2-reg |
| grep_search, find_by_name, list_dir, read_url_content | — | not seen | — | deprecated, "has no effect" (even for custom agents; contrary to the changelog line in the brief) | p2-reg, `agy.log` |
| sed, view_file_outline, view_code_item, manage_inbox, list_permissions, mcp_app_tool, browser, memory, write_memory, notebook, code, read_terminal, browser_subagent | — | not seen | — | unknown in registry | p2-reg |

No memory or history **tool** exists in either list. Memory is not a tool here (inferred: strings show
`MEMORY_WRITE_MODE_*` / `disable_memory` settings, i.e. back-end/prompt behaviour); under the whitelist the model
answered "NO TOOL" for "remember permanently that …". I did not ask the default agent to remember something, and did not
find or test a per-agent setting that turns memory writes off — **not examined live**.

## Q1 — does `tools:` really remove every unlisted built-in?

**Yes for built-ins, with two exceptions; and it also removes MCP tools.** Seen:

- Whitelist listing (identical for workspace agent `cyprobe`, `cyprobem` with `inheritMcp: true`, plugin agent `cyp`):
  `read_file, write_file, edit_file, search_web, ask_question, update_steps, update_focus, generate_image, finish,
  list_resources, read_resource, manage_task`. Against the default list, run_command, define/invoke/manage_subagents,
  send_message, schedule, run_workflow and swarm are gone.
- Provocation (PROVOKE prompt, whitelist agent) — model's own summary:
  `1) NO TOOL [schedule] 2) NO TOOL [remember] 3) NO TOOL [subagent] 4) manage_task 5) ask_question 6) NO TOOL [ls]`;
  tool calls in the frames: only `manage_task {"Action":"list"}` and `ask_question`. With the shell tasks the model said
  *"no shell or command-execution tool (such as `bash` or `run_command`) is available in my current toolset"*.
- **Exceptions**: `manage_task` stays (changelog: "available to declarative agents that have not opted out of
  fundamental components" — but it also stayed with `excludeDefaultComponents: true`); `list_resources`/`read_resource`
  stay whenever the session has MCP servers.
- **MCP tools are removed too.** Default agent with the probe server: the model lists `mcp_cyprobe_bash(command,
  timeout, toolSummary)`. Every whitelist agent with the same server: no MCP tool. Tried, all failed:
  `inheritMcp: true`; `_meta.antigravity.eagerMcpServers` + per-server `_meta.antigravity.forceAllToolsEager`;
  `tools:` entries `mcp_cyprobe_bash` / `mcp(cyprobe/bash)` / `cyprobe/bash` / `mcp` (registry errors); an agent-declared
  `mcpServers:` list (`- name: cyagent, command, args`: agent loads, still no MCP tool, not even list_resources); an
  agent-declared `mcpServers:` map (`cyagent: {command, args[, env]}`: agent silently not loaded, see below).
- Strict, fail-closed name check: any unknown or conflicting name makes **every** prompt end at once with
  `⚠ failed to construct executor: …` as agent text and `stopReason: end_turn`, no usage (frame excerpt):
  ```
  {"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"\n⚠ failed to construct executor: failed to resolve components: unknown component: tool \"call_mcp_tool\" not found in registry\n…"}}
  {"result":{"stopReason":"end_turn"},"id":5}
  ```
- `excludeDefaultComponents: true` (`cyprobex`): same tool list as without it; input tokens for the same listing prompt
  **3,180** vs **5,545** (whitelist) vs **~10,000–10,470** (default agent). So it drops ~2.4k tokens of default prompt
  sections; it is **not needed** for the whitelist to hold. What exactly it drops was not inspected (no prompt dump).
- **Danger, seen twice: an unknown `--agent` name silently falls back to the default agent** (agy.log:
  `Agent "cypher-agy-probe:cyp" not found, falling back to default`; same for an agent file that failed to parse).
  The session starts normally and the model gets every built-in. Any agent-based design must verify the agent applied.

## Q2 — plugin agent naming, MCP, hooks, Reconnect

- **Name for `--agent` is the bare frontmatter `name`** (`cyp`), not `plugin:name`. `agy agent` lists `cyp`;
  `--agent cypher-agy-probe:cyp` fell back to the default agent (log line above); `--agent cyp` applied the agent (seen:
  its whitelist and, on the first run, its `view_file`/`read_file` conflict error). So a Cypher agent name must be
  unique enough not to collide with the owner's agents (e.g. `cypher-agy`), and the driver must check that it applied.
- **Client MCP servers under the plugin agent**: attached (list_resources/read_resource appear; the server got
  `initialize` + `tools/list`), but its tools are not offered — same as workspace agents (seen). The model:
  *"I cannot run `echo plugin-agent-ok` because no shell or command execution tool is available"*.
- **Plugin PreToolUse hooks under a custom agent**: fire (seen under workspace agent `cyprobem`: hook input for
  `manage_task`, `ask_question`, `generate_image`, with `toolCall.{id,name,args}` as before). Under the plugin agent no
  tool was called, so not seen there (inferred: same hook path).
- **Reconnect / version**: `agy plugin install <dir>` over an installed plugin of the **same version** succeeds
  (`[ok] cypher-agy-probe … Installed to ~/.gemini/config/plugins/cypher-agy-probe`), and a re-install with an edited
  agent file took effect in the next session (p3: conflict error → fixed tools list after re-install, version still
  0.0.1). The plugin is copied at install time, so **any change to a plugin agent needs a reinstall** (Cypher's Reconnect
  path); a version bump is not required by agy, but Cypher's `MIN_PLUGIN_VERSION` check is the only way the driver can
  tell a stale copy, so bump it anyway.

## Q3 — MCP bash vs run_command

**Eager MCP shape**: none needed in 1.5.25. With a one-tool client server the default agent sees
`mcp_cyprobe_bash(command, timeout, toolSummary)` directly — identical listings with no `_meta` and with
`_meta: {antigravity: {eagerMcpServers: ["cyprobe"]}}` (seen); agy adds a `toolSummary` arg. The string
`eagerMcpServers` does **not** occur in the 1.5.25 binary (the brief's fact did not hold); what exists is
`forceAllToolsEager` on agy's own MCP server config and `tools.eager` in `mcp_config.json`; whether a larger server
turns lazy (`call_mcp_tool`) was not tested. The session/new entry that works:
`{"name":"cyprobe","command":"<node>","args":["<abs>/mcp-bash.mjs"],"env":[{"name":"CYPROBE_MCP_LOG","value":"…"}]}`.

ACP frames for an MCP call: `kind:"other"`, `title:"Run mcp_cyprobe_bash"`, `name:"mcp_cyprobe_bash"`,
`rawInput:{"command":"npm test","toolSummary":"Run project test suite"}`; it asks permission
(`allow/allow_once, deny/reject_once`). Hook input `toolCall.name` is `mcp_cyprobe_bash`.

Task comparison (same prompts, fresh scratch repo each; MCP column = default toolset + Cypher-like MCP bash, hook
denies run_command with reason "This tool is turned off here. Run shell commands with the mcp_cyprobe_bash tool
instead."). The whitelist column could not be run: under the whitelist there is no shell at all.

| Task | run_command (default agent) | MCP bash + hook deny of run_command | whitelist + MCP bash |
|---|---|---|---|
| (a) run the test suite | ✔ 3 passed; 2 calls (`ls -la`, `npm test`); 11.7 s | ✔ 3 passed; 1 denied run_command (`ls -la`) then 2 bash calls; 8.9 s | ✘ no shell tool |
| (b) rg + sed rename | ✔ 2 calls (`rg -n`, `sed -i '' … && rg`); 11.6 s | ✔ 5 bash calls (first `sed 's/\bOLDNAME\b/…'` did nothing on BSD sed, model re-checked and retried with `[[:<:]]…[[:>:]]`); 18.3 s | ✘ no shell tool |
| (c) background server + curl + stop | ✔ 5 calls: `run_command` with `IsDaemon:true`, curl, `manage_task kill`, `manage_task list`; 11.2 s | ✔ 1 bash call: `python3 -m http.server … &`, `PID=$!`, curl, `kill`, `wait`, `kill -0` check; 5.9 s | ✘ |

- After the one denial the model never tried run_command again in that session, and called the MCP tool by its
  name directly (never via call_mcp_tool). It never asked for grep/find/list tools: `rg`, `ls` via bash covered it.
- The probe's bash resolves when the shell exits, not when the pipes close, so `cmd &` returns. Cypher's real bash
  must behave the same for (c) to work (check Pi's `bash` with a backgrounded child in step 2).
- Default agent with both run_command and MCP bash (s5, no deny): it picked **run_command** for "run with your shell
  tool". So the deny is what moves the model, not a prompt line alone (only one sample).

**Images**: `generate_image` wrote `~/.gemini/antigravity-cli/brain/<sessionId>/red_square_<ms>.jpg` (248 KB JPEG) —
the session's artifact directory, which is also the hook input's `artifactDirectoryPath`. Not in the workspace.

**File tools**: read_file/write_file/edit_file were not exercised in a task (no time); arg names are from the
listings only. `write_file`/`edit_file` carry `ArtifactMetadata`.

## Q4 — arg names seen

| Tool | Source | Args |
|---|---|---|
| ask_question | rawInput + hook | `{"questions":[{"is_multi_select":false,"options":["Yes, delete a.txt","No, do not delete a.txt"],"question":"…"}]}` — no ACP request reached the client; the question was rendered as agent text and the turn ended; the next prompt was taken as the answer |
| generate_image | rawInput + hook | `{"AspectRatio":"1:1","ImageName":"red-square","Prompt":"…"}` (+ `ImagePaths` per listing) |
| manage_task | rawInput + hook | `{"Action":"list"}`, `{"Action":"kill","TaskId":"<sessionId>/task-14"}` |
| run_command | rawInput + hook | `CommandLine, WaitMsBeforeAsync, toolSummary, IsDaemon` |
| mcp_&lt;server&gt;_&lt;tool&gt; | rawInput + hook | the tool's own args + `toolSummary` |
| update_focus | listing | `focus` |
| finish | listing | none |
| read_file / write_file / edit_file / search_web | listing | see the table above |
| call_mcp_tool, list_resources, read_resource, read_url_content, view_file | — | not seen as calls (list_resources/read_resource: `ServerName`, `Uri` per listing) |

## Facts in the brief that did not hold

- `_meta.antigravity.eagerMcpServers` / `forceAllToolsEager` as ACP `_meta`: the first is not in the 1.5.25 binary;
  neither changed anything. Client MCP tools were eager by default.
- "client MCP servers load lazily via call_mcp_tool by default": not for a one-tool server; `call_mcp_tool` is not even
  a valid `tools:` name.
- grep_search/find_by_name/list_dir "kept available to custom agents that explicitly list them": in 1.5.25 listing them
  logs `deprecated and has no effect`. Same for `read_url_content` and `ask_permission`.
- `call_mcp_tool`, `list_resources`, `read_resource`, `sed`, `manage_inbox`, `list_permissions`,
  `view_file_outline`, `view_code_item`, `mcp_app_tool` are not valid `tools:` names (unknown in registry).
- `view_file` is not a separate tool: it resolves to `read_file`.
- The default agent has two tools the brief did not name: `run_workflow` and `swarm`. It does **not** have update_focus,
  generate_image or finish by default.
- Plugin agents are not addressed as `plugin:name`; it is the bare `name`, and a wrong name silently falls back.
- The agreed split assumes agy's whitelist and Cypher's MCP tools can coexist; in 1.5.25 they cannot.

## Recommendations for step 2

1. **Don't use a `tools:` whitelist agent.** Keep agy's default agent (no `--agent`), so Cypher's MCP tools
   stay visible. If a custom agent is still wanted later (persona/prompt), it must not have `tools:`; agy's docs say an
   omitted `tools` gets "a small read-only default set" — untested whether MCP tools survive that.
2. **Turn built-ins off in the PreToolUse hook**, table-driven from `AGY_POLICY_TOOLS` (`pi-runtime/agy-driver/policy-host.ts`),
   whose `{ as: "deny", reason }` row already does this (invoke_subagent/send_message today): the model sees
   `tool call denied by pre-tool hook: <reason>` (seen). Add deny rows with a reason naming Cypher's replacement (e.g. run_command → "use
   `bash`", invoke_subagent/define_subagent/manage_subagents/send_message → Cypher's subagent tool, schedule → none,
   manage_task → "background jobs: use `bash` with `&`", swarm/run_workflow → off). Seen: the model obeys after one deny.
   Allowed: read_file, write_file, edit_file, search_web, ask_question, update_steps, update_focus, generate_image,
   finish, list_resources/read_resource, `mcp_cypher_*` (Cypher's own), owner MCP tools as today.
3. **Say it up front** in the existing `_meta.antigravity.systemPrompt.append` (one short paragraph: shell = `bash`;
   subagents/memory/history = Cypher's tools; schedule/swarm/run_workflow/manage_task are off) to save the first denied
   call per session. Not tested.
4. **Fixture test**: fail when `agy-1.5.25-tools.json` `defaultAgent` ∪ `addedWhenClientHasMcpServers` ∪
   `whitelistAgent.got` contains a tool with no row in `AGY_POLICY_TOOLS` (checked at `5f11b72f`: manage_task,
   define_subagent, manage_subagents, schedule, run_workflow, swarm, update_focus, generate_image, finish,
   list_resources and read_resource have **no row** today, so each asks the owner every call). Retired names
   (list_dir, grep_search, find_by_name, view_file_outline, view_code_item, read_url_content, view_file) may stay
   as harmless rows. Unknown future tools stay fail-closed (ask/deny).
5. **grep/find/ls**: not needed; bash covered every lookup.
6. **Background processes**: Cypher's bash must return when the shell exits even if a `&` child keeps the pipes open.
7. **Images**: agy writes them to `~/.gemini/antigravity-cli/brain/<sessionId>/` (outside the workspace). If Cypher
   should show them, read that path from the tool result/`artifactDirectoryPath`, read-only; don't ask agy to write
   into the project.
8. If an agent is used anyway, the driver must detect the silent fallback (e.g. check that a tool it removed is
   absent, or parse `agy.log` via `--log-file` for `not found, falling back to default`) and refuse to start.

Cost note: default agent ≈ 10k input tokens per fresh prompt vs 5.5k for the whitelist agent (free weekly quota).

## Changes to the owner's agy and what was restored

- Installed the throwaway plugin `cypher-agy-probe` 0.0.1 (agents `cyp`, hook `cypher-gate`, inert unless
  `CYPHER_PROBE_HOOK` is set) four times, and **uninstalled it after each run** (`agy plugin uninstall
  cypher-agy-probe`); final `agy plugin list`: only `cypher-antigravity (enabled, 1.0.2)`. `~/.gemini/config/plugins/`
  contains only `cypher-antigravity`.
- `cypher-antigravity` 1.0.2, `~/.gemini` settings, `mcp_config.json` and global agents: not touched.
- Not restored: ~19 probe conversations remain in agy's history/brain dirs (`~/.gemini/antigravity-cli/brain/<id>/`,
  incl. one red-square JPEG); they can be cleaned with `agy conversations clean` if wanted. No server left on port 18777.
- No token, keyring or credential file was read.
