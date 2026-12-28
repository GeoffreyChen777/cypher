# Runtimes: Pi for model providers, the Agent SDK for the Claude subscription

Status: **design** (runtime redesign, phase 0, step 2, 2026-11-26; phase 1 built; phase 2a probes and wire 2026-11-26). The Claude runtime is not built yet.
Step 1's evidence is in
[prototypes/claude-runtime/RESULTS.md](../../prototypes/claude-runtime/RESULTS.md) (harness
in [prototypes/claude-runtime/](../../prototypes/claude-runtime/), raw logs in
`~/.cypher-development/runtime-redesign/`). Code references are against `origin/main`
`e01dc9d6`. §12 says what step 1 changed; §14 records the owner's decisions D1–D9
(decided 2026-11-26), which the sections below already follow. Phase 2a's live probes
(2026-11-26, RESULTS.md "Phase 2 probes") answered most of §15; §15.1 lists the answers and
the sections they changed. The driver ↔ harness wire is pinned in
[`agent-events-v1.json`](../../protocol/vectors/agent-events-v1.json).

Related: [Pi RPC harness](pi-rpc.md) (today's only harness),
[Permission control](permission-control.md) and [Permission friction](permission-friction.md)
(the policy this design moves), [chat2 sync](chat2-sync.md) (how transcripts reach devices),
[Agent bots](agent-bots.md) and [Memory](memory.md) (tools the runtimes must carry).

## 1. Why two runtime classes

Today every chat runs on Pi (`crates/harness/src/pi.rs`). A Claude **subscription** model is
a Pi provider, `claude-bridge/*`, served by `pi-claude-bridge`: per turn it starts a Claude
Code (CC) process with `tools: []`, mirrors the Pi session onto a throwaway CC transcript in
`~/.claude/projects/<cwd>/`, and hands Pi's tools to CC. That costs:

- four Runtime patches only for the bridge (`pi-claude-bridge-context-files`,
  `-response-model`, `-session-cleanup`, `-web-search`) plus `pi-web-search-claude-code`
  and the `pi-agent-squad-prompt-options` workaround for prompts the bridge dropped;
- a class of bugs from keeping two transcripts in step: the 2026-11-25 "Session boundary …
  is absent from the transcript" wedge (late CC writers recreating a deleted mirror; fixed
  by PR #92, shipped in Runtime 1.5.2.6, see the long comment in
  `pi-runtime/patches/pi-claude-bridge-session-cleanup.mjs`);
- latency: step 1 measured the SDK ~0.5 s faster cold and ~0.3 s faster per warm turn than
  the bridge (RESULTS.md §6), before Cypher's six extra extensions are loaded;
- CC's own tools (WebSearch, WebFetch, Artifact) are out of reach without more patches.

Model providers (API keys, OpenAI, Devin, NewAPI, …) have none of these problems: Pi *is*
their agent loop. So:

| Runtime class | Serves | Agent loop | Transcript truth | Driver |
|---|---|---|---|---|
| **Pi** (unchanged) | every model-type provider in Pi's catalogue | Pi | Pi session file (`--session-dir`) | `pi --mode rpc`, `crates/harness/src/pi/` |
| **Claude** (new) | the owner's Claude subscription (OAuth) | Claude Code, via `@anthropic-ai/claude-agent-sdk` | CC transcript (one per chat, resumed by id) | a Node driver per chat, `crates/harness/src/claude/` (new) |

One long-lived SDK `query()` per chat, with the prompt as a never-ending
`AsyncIterable<SDKUserMessage>` — the shape step 1 ran for every experiment. Both classes
share one policy service (§5) and one Cypher tool set (§6); the engine, journal, doc fold,
sync and every client stay runtime-agnostic because both emit the same `AgentEvent`s.

```mermaid
flowchart LR
  E["engine: session engine, journal, doc fold"] -->|"Harness trait"| PH["PiHarness"]
  E -->|"Harness trait"| CH["ClaudeHarness (new)"]
  PH -->|"pi rpc JSONL"| PI["pi process"]
  CH -->|"driver JSONL"| DR["claude driver (Node)"]
  DR --> SDK["SDK query() → claude child"]
  PI --> POL["policy service (library)"]
  DR --> POL
  PI --> TOOLS["Cypher tools"]
  DR --> TOOLS
  TOOLS -->|"engine IPC: StartSubagent, BotTool, MemoryTool"| E
```

## 2. The runtime interface

The engine-side seam stays the `Harness` trait (`crates/harness/src/lib.rs:212`): `run()`
takes a `RunRequest` plus `RunControls` (input bridge, steering mailbox, interrupt token,
`RunHostContext`) and returns a stream of `AgentEvent`s ending in `Done`. The Claude runtime
implements it; nothing above `cypher-harness` learns a new verb except fork and handoff.

| Operation | Today (Pi) | Claude runtime | Step-1 evidence |
|---|---|---|---|
| **start** | spawn `pi --mode rpc`, `prompt` (`session/run.rs:1153`) | spawn driver; driver calls `query({prompt: iterable, options})`, pushes the first `SDKUserMessage` with `uuid` = Cypher message id | 1a, 4c |
| **send** (parked chat) | `prompt` with `streamingBehavior:"steer"` | push the next `SDKUserMessage` into the same iterable | 1c |
| **steer** (mid-run) | `prompt` steer → `Steered` at next `message_start` (`pi.rs` header) | push into the iterable; CC folds it into the running turn at the next model call; the `result` lists every folded uuid in `user_message_uuids` | 1c |
| **interrupt** | RPC `abort`, then SIGTERM/SIGKILL (`session/run.rs:817`) | `Query.interrupt()` (~100 ms); the driver remembers it asked, because the turn ends as `error_during_execution`, not "interrupted" | 1d, 1e |
| **answer** | `extension_ui_request` → `InputRequested` (`session/ui.rs`) | canUseTool (or the `ask_user` tool) awaits `request_input`; ≥10 min waits are fine | 2c |
| **resume** | `switch_session <path>` | `resume: <sessionId>`; tolerate CC's synthetic "interrupted" tool_result and "No response requested." entries | 1f |
| **fork** | helper process aligning visible prompts by text (`crates/harness/src/pi/fork.rs`) | `forkSession(sid, {upToMessageId})` or `resume + resumeSessionAt + forkSession: true`; exact by uuid, ~7 ms | 4a–4c |
| **handoff** | none | new session on the other runtime/host, seeded with a brief (§8) | — |

The driver speaks a Cypher-owned JSONL wire on stdio, not Pi's RPC: control frames in
(`start {config}` first, then `send {uuid, text, attachments}`, `interrupt`,
`answer {requestId, answers}`, `level`, `close`), and out `{"type":"event","event":<AgentEvent>}`
(the proto's serde shape, `crates/proto/src/agent.rs:566`) plus a few driver frames (`ready`
with the wire version, `policyAsk` for every owner dialog, `askWithdrawn`, `reaped`). The
harness never emits `InputRequested` itself: it hands `policyAsk`'s questions to
`RunControls.request_input`, and the engine emits the events, as for Pi's dialogs. SDK churn is absorbed in the
driver, which ships in the Runtime bundle next to the SDK it already contains; the Rust
module is transport and process lifecycle only (StderrTail, SIGTERM→SIGKILL, the reap of
§6.3). A cross-language vector file of driver output lines (`agent-events-v1.json` under
`protocol/vectors/`, new) pins the TS emitter against the Rust decoder.

### 2.1 SDK messages → AgentEvent

| SDK message | AgentEvent | Notes |
|---|---|---|
| first `system/init` of a process | `SessionStarted {harness, model, tools, cwd, session_id}` | init is re-sent **every turn** (surprise 6): later ones only refresh model/tools |
| `system/init.slash_commands` | `AvailableCommands` | |
| `stream_event` `content_block_delta/text_delta` | `TextDelta` | API-chunk granularity (1a) |
| `stream_event` `thinking_delta` | `ReasoningDelta` | Haiku 5.5 thinks by default (surprise 9) |
| `stream_event` `input_json_delta` | — | the tool call is emitted whole from the `assistant` message (~10 ms before policy runs, 1b) |
| `command_lifecycle {state: "started"}` for a steer's uuid (not the turn's first) | `Steered {prev, next}` | the engine splits the doc entry there. CC writes it right after the running tool's `tool_result` (and the steer's `isReplay` echo), ~1 s before the next `message_start` (probe f); a parked chat's next send opens its turn the same way |
| `assistant` content `tool_use` | `ToolCall {id: tool_use.id, call}` (§4) | |
| `assistant` message end (grouped by `message.id`) | `AssistantMessageCompleted {id, model}` | `model` = what the API said answered (replaces the `response-model` patches) |
| `user` content `tool_result` | `ToolResult {id, is_error, output (capped), permission}` | `permission` comes from the policy record for that `tool_use_id` |
| Cypher tool side channel (§6) | `ToolProgress {id, output}` | throttled per id like `on_tool_update` (`session/run.rs:496`) |
| `user` synthetic `[Request interrupted …]` | — | dropped; the driver's own interrupt flag labels the turn |
| `system/compact_boundary` | `ContextUsage` refresh + `Notice` "Context compacted" | as Pi's `compaction_end` (`session/run.rs:317`) |
| `system/thinking_tokens`; rate-limit status messages | dropped; `Notice` | the rate-limit warning the bridge's `notify` gives today |
| `result` `success` | `Usage`, `ContextUsage`, then `Done {Completed, result, session_id}` | `user_message_uuids` lists every steer the turn folded (each already got its `Steered`) |
| `result` `error_during_execution` after our interrupt | `Done {Interrupted}` | |
| `result` other errors, driver EOF | `Error` + `Done {Errored}` | the next send resumes by id (1f) |
| canUseTool waiting for the owner | `InputRequested` / `InputResolved` | built by the policy service's ask adapter (§5.2) |

## 3. Process model of a Claude chat

```mermaid
sequenceDiagram
  participant Eng as engine
  participant Drv as driver (Node, per chat)
  participant CC as claude child (SDK)
  participant Pol as policy (in driver)
  participant T as Cypher tool (in driver)
  Eng->>Drv: spawn (own process group), start {config}, send {uuid, text}
  Drv->>CC: SDKUserMessage {uuid}
  CC-->>Drv: assistant tool_use
  Drv-->>Eng: ToolCall
  CC->>Pol: PreToolUse
  Pol-->>CC: allow / deny / rewrite / ask
  CC->>Pol: canUseTool (only after the hook's ask)
  Pol-->>Eng: policyAsk → request_input (owner's phone)
  Eng-->>Pol: answer
  CC->>T: MCP call (in-process, AbortSignal)
  T-->>Eng: ToolProgress (side channel)
  T-->>CC: result
  CC-->>Drv: tool_result, deltas, result
  Drv-->>Eng: ToolResult, TextDelta, Done
```

- One driver per chat, parked between turns while the chat's mailbox lives — the same
  lifecycle as a Pi child today, including the close after idle (D9, decided): a parked
  run nobody comes back to is reaped after the engine's `SESSION_IDLE`
  (`crates/engine/src/session/engine/run_task.rs:224`), which ends the driver and its CC
  child; the next send starts a new driver that resumes by id (~0.3 s, 1f). Crash containment and per-chat env (`CYPHER_CHAT_ID`,
  `CYPHER_TASK_ID`, `CYPHER_OWNER_WORDS`, level file; `crates/harness/src/pi/spawn.rs`) carry
  over unchanged. Cost: driver Node plus a CC child (~230–260 MB for a parked `prewarm()`
  spare, RESULTS.md API table); not kept warm past the idle grace, and `prewarm()` stays
  off until measured.
- Options every session sets (step 1's working set): `tools` allowlist (§4),
  `mcpServers: {cypher: createSdkMcpServer(...)}`, `canUseTool` + `hooks.PreToolUse` → policy,
  `includePartialMessages: true`, `settingSources: []`,
  `settings: {disableClaudeAiConnectors: true}`, `env: {...process.env,
  ENABLE_CLAUDEAI_MCP_SERVERS: "false", CLAUDE_CODE_ARTIFACT: "1",
  CLAUDE_CODE_ARTIFACT_DELETE: "1"}` (Artifact on, D4: publish and delete, each asked;
  `env` *replaces* the child env), `settings.fastMode` from the chat's toggle (§7.1),
  `disallowedTools` for anything CC adds unasked (`ArtifactComments`, `ArtifactData`),
  `systemPrompt` preset + append (§7), `cwd` = the chat's cwd, and CC's default transcript
  store `~/.claude` (§10: D2's fallback, because Keychain OAuth does not follow a
  non-default `CLAUDE_CONFIG_DIR`, probe d). Steers are pushed at default priority, never
  `priority: "now"` (that cancels the running tool and the turn, probe f).
- The driver must be the long-lived owner: in-process MCP tools die with it (RESULTS.md
  "Why in-process MCP").

## 4. Tool kinds

Rule: CC runs only **read-only built-ins (`Read`, `Glob`), its web tools and Artifact**;
anything that writes to disk or executes is a Cypher tool, so the same enforcement code
(checked filesystem operations, Landstrip for shell) runs on both runtimes. `tools` is a
real allowlist for built-ins (5c); `Bash`, `Edit`, `Write`, `Grep` (D3: Cypher's `grep`
serves search), `Agent`/`Task`, `NotebookEdit`, `ExitPlanMode` stay out. Artifact is the
one outward-facing built-in (D4, decided 2026-11-26; delete amended by the owner the same
day): it is on, and the floor asks the owner before every publish **and every delete**.
This reverses the step-2 recommendation to leave Artifact off.

| Tool the model sees | Runtime | `ToolCall` variant (`crates/proto/src/agent.rs:252`) | Policy entry | Parallel |
|---|---|---|---|---|
| `Read` | CC built-in | `ReadFile {path}` | PreToolUse only (auto-allowed in cwd, 2a) | CC decides |
| `mcp__cypher__grep` (not CC's `Grep`, D3) | Cypher | `Search {pattern, path}` | PreToolUse + checked fs ops (sensitive files excluded) | yes (`readOnlyHint`) |
| `Glob` | CC built-in (D3) | `Glob {pattern}` | PreToolUse | CC decides |
| `WebSearch` | CC built-in | `WebSearch {query}` | PreToolUse → canUseTool | — |
| `WebFetch` | CC built-in | `WebFetch {url, prompt}` | PreToolUse → canUseTool | — |
| `TodoWrite` | CC built-in | `Todo {items}` under `LIVE_PLAN_TOOL_ID` | PreToolUse | — |
| `Artifact` (publish/delete on claude.ai) | CC built-in, **on** (D4; `CLAUDE_CODE_ARTIFACT=1`, `_DELETE=1`) | `Unknown {name:"Artifact", input}` (publish `{file_path}`, delete `{action:"delete", url}`; CC's `__artifact*` keys dropped) | PreToolUse `ask` → canUseTool; both are outward-facing, so the floor asks the owner for every publish and every delete | — |
| `ArtifactComments`, `ArtifactData` | CC adds them with Artifact | `Unknown {name}` | `disallowedTools` (D4 enables publish and delete only) | — |
| `mcp__cypher__bash` | Cypher | `Exec {command}` | PreToolUse → canUseTool | no |
| `mcp__cypher__write/edit/ls` | Cypher (`read` and `find` stay Pi-only: CC's `Read` and `Glob` serve them, D3) | `WriteFile` / `EditFile` / `Search {path}` | PreToolUse + checked fs ops at execution | `ls` yes |
| `mcp__cypher__subagent` | Cypher | `Unknown {name:"subagent"}` (as Pi today, `crates/doc/src/parts.rs:558`) | PreToolUse → canUseTool | **yes** (`readOnlyHint`) |
| `mcp__cypher__ask_user`, `request_permission` | Cypher | `Unknown` (as Pi today) | own flow | — |
| bot / memory tools | Cypher | `Unknown` / `Mcp` (as Pi today) | per-call engine checks | read-only ones yes |
| owner's MCP servers (Settings → MCP) | passed as stdio/http `mcpServers` | `Mcp {server, tool, input}` | `toolOverride` as today | per server's hints |

The Rust mapping is a table, like `pi_typed_call` (`crates/harness/src/pi/wire.rs:294`); the
driver strips the `mcp__cypher__` prefix so a Cypher tool decodes exactly as its Pi twin. A
cross-language vector `tool-kinds-v1.json` (new, `protocol/vectors/`) lists `(runtime, name,
input) → ToolCall` and runs in the Rust harness and the iOS chip tests.
Phase 1 (2026-11-26) wrote it for the Pi names (27 rows, checked against `pi_typed_call` by
cypher-harness `tool_kinds_vectors`); one row pins why the prefix must be stripped (a server
the run does not list splits at the first `__`, so `mcp__cypher__bash` would decode as
`Mcp {server: "cypher"}`). Phase 2a added the 27 `runtime: "claude"` rows (the built-ins,
Artifact publish/delete, every `mcp__cypher__*` tool, a bot and a memory tool, owner servers);
the Pi check skips them, crates/harness/src/claude/ checks them, and the iOS chip test comes
later in phase 2.

## 5. The policy service

### 5.1 What moves

`pi-runtime/extensions/cypher-permissions/` (~24k lines) is already a library behind a thin
Pi extension: `Permissions` (`core.ts:718`) decides from a `RequestContext`
(`cypher-permissions.ts:141`), and the Pi-specific parts are few. Extraction = move the
folder to a runtime-neutral package (`pi-runtime/policy/`, shipped in the same bundle) and
give it a host adapter instead of Pi's `ExtensionContext`:

| `RequestContext` today | Pi host adapter | Claude host adapter |
|---|---|---|
| `ui.select(title, options)` | `ctx.ui.select` → `extension_ui_request` | `policyAsk` frame → engine `InputRequested`; resolves inside canUseTool |
| `branch()` (conversation for the judge, owner turns) | `sessionManager.getBranch()` | the driver's running transcript (user texts by uuid, recent tool calls) |
| `complete(system, prompt)` (the judge, `core.ts:1255`) | `ctx.modelRegistry.stream` | a one-off tool-less SDK `query()` (what `cypher-permissions-replay/eval/models.mjs` already does live) |
| `appendEntry` (chat grants, roots, created records) | Pi custom session entries | a per-chat sidecar JSONL next to the CC transcript; copied on fork |
| `abort()` | `ctx.abort()` | `Query.interrupt()` |
| `signal`, `toolCallId`, `cwd` | as today | canUseTool `signal`, `toolUseID`, `cwd` |

Everything already file-backed and cross-process stays where it is: `permissions.json`,
the level file (`level.ts`), the ledger, denials, audit log, task ids.

**Done in phase 1 (2026-11-26).** The library is `pi-runtime/policy/` (stage: `<runtime>/policy/`;
the stage keeps `extensions/cypher-permissions/level.ts` as a re-export, because shipped
desktops' `follows_live_levels` looks for it there). `policy/host.ts` names the two hosts:
`RequestHost` (the table above, per decision; `RequestContext` is its alias) and `ChatHost`
(`appendEntry`, `transcript`, `ownerWordsNow`, `levelNow`; `Permissions.useHost`). The Pi
extension builds both from `ExtensionContext`; no library module imports anything but `./`
and `node:`. The tests and `cypher-permissions-replay/` stay in `pi-runtime/extensions/`.
Still Pi-shaped for phase 2: Landstrip is found through `PI_PACKAGE_DIR` (sandbox.ts
`requireLandstrip`), the tool vocabulary is Pi's (D3 table), and `config.judge.model` is a
Pi `provider/model` id.

### 5.2 Process model and order of calls

The policy runs **in-process in each runtime's host process** (the Pi child via its
extension; the driver via its hooks), one `Permissions` per chat process, exactly as today.
Not a daemon: both hosts are Node, the state is already file-backed for cross-chat rules,
a daemon would add an IPC hop and a single point of failure to every tool call, and
in-process is also what makes `mcpServer.source === "sdk"` a trust anchor.

On the Claude runtime the **PreToolUse hook is the entry point** for every call (2a):

1. PreToolUse → `policy.decide(tool, input)` → `allow` (with optional `updatedInput`),
   `deny` (reason reaches the model), or `ask`.
2. `ask` forces canUseTool even for auto-allowed reads (step `read-secret-ask`); canUseTool
   then runs the slow part — judge, owner question — and returns `allow`/`deny`.
3. A hook `allow` is final: CC then skips its own prompt, so canUseTool is not called even
   for a Read outside cwd, WebFetch or an MCP tool (probe b). The hook therefore always
   answers `allow`, `deny` or `ask`, never `{}`: with `{}` CC falls back to its own rules and
   calls canUseTool for every MCP tool and web tool. canUseTool is then only the owner-ask
   path; a canUseTool call with no `ask` recorded for its `tool_use_id` (the two calls share
   it, 2d) is answered from the hook's recorded decision, else denied (fail closed). CC's
   `suggestions` are ignored.
4. Cypher tools re-check at execution (checked fs ops, Landstrip), so a policy bug in
   step 1 cannot widen what a write or command touches.

Owner waits stay in canUseTool (10.5 min verified, 2c; it has the abort signal the driver
turns into `askWithdrawn`). PreToolUse may also take its time: a hook that answered after
150 s, with no matcher `timeout`, was honoured and the tool ran (probe c), so the judge's
model call (seconds) can run in the hook. Rewrites work in both (2b), but the model notices
them, so the policy prefers deny-with-reason and, when it does rewrite, says so in the result.

### 5.3 Keeping the eval sets green

- Phase 1 moves code, not behaviour: every suite in `pi-runtime/package.json` `test` (the
  `cypher-permissions-*.test.mjs` family, replay against `audit-2026-11.json`) and the
  staged suites keep importing the same sources from the new path and must pass unchanged.
- **Parity suite** (new): every replay and eval case is fed through both adapters — the Pi
  `tool_call`/`execute` path and a fake SDK that calls PreToolUse then canUseTool with the
  CC tool vocabulary — asserting the same outcome, reason class and owner question. The
  pairs (Pi `bash` ↔ `mcp__cypher__bash`, Pi `read` ↔ CC `Read`, Pi `find` ↔ CC `Glob`,
  Pi `grep` ↔ `mcp__cypher__grep`, …; D3) live in one JSON table
  shared by both, `policy-calls-v1.json`.
- `cypher-permissions-replay/eval/` (blind, mutation, red-team sets) gains a `--runtime
  claude` switch; live judge runs stay manual (they need the network and the account).

**Done in phase 1 (2026-11-26), Pi half.** [`policy-calls-v1.json`](../../protocol/vectors/policy-calls-v1.json)
holds the pairs (D3; `args` renames, e.g. `read.path` → `Read.file_path`) and all 204 rows of
the audit replay (174 cases + 30 probes): the Pi call, the Claude call, and the expected
outcome, reason class (`decidedBy`, `tier`, `kind`) and owner questions (title + options).
[`pi-runtime/tools/policy-calls.staged.test.mjs`](../../pi-runtime/tools/policy-calls.staged.test.mjs)
puts each row through the permission extension's real Pi adapter (`installPermissions`, the
registered tool's `execute`; Pi's `ExtensionContext` faked: dialogs answer Deny, the judge
stubbed through `modelRegistry.stream`, a shell that runs nothing, every `CYPHER_*` variable
dropped so a run from inside a chat cannot reach that chat's engine) and asserts the vector's
outcome, reason class and each question's headline and options, and that the library alone (the
replay) gives the same outcome, tier, kind, `decidedBy` and, word for word, the same question
(the adapter's machine-readable line also carries the call's `toolCallId`). Full question text is
held to the library's in the same run rather than to the vector because a note can read the
host: row #136's floor note differs inside the agent sandbox (cause not traced; likely the
hidden process list). It runs in `package-pi-runtime.sh` and `test:staged`. The fake-SDK half is a
skipped test until phase 2. The stored eval corpora (`~/.cypher-development/permissions-eval/`,
not in the repository) still run at the library level only, by hand (`run-evals.sh`); feeding
them through both adapters comes with the `--runtime claude` switch.

## 6. The Cypher tools

### 6.1 One tool module, two adapters

Tools are defined once (name, JSON schema, `handler(args, {signal, progress, toolUseId, chat})`)
and registered by two adapters: a Pi extension (`registerTool`) and the in-process SDK
server (`createSdkMcpServer` + `tool()`; the adapter converts the JSON schema to the zod
shape `tool()` wants). The file and shell tools reuse Pi's own factories
(`createBashToolDefinition`, `createReadToolDefinition`, … from
`@earendil-works/pi-coding-agent`) wrapped with the checked operations, as
`cypher-permissions.ts` does today — so the model-facing schemas and the enforcement are
identical on both runtimes.

| Tool | Source today | Notes |
|---|---|---|
| `bash` (exec) | `cypher-permissions.ts` + Landstrip | streams stdout/stderr lines as `ToolProgress`; 15-min run verified (3a); cancel via `extra.signal` (1e) |
| `read`, `write`, `edit`, `ls`, `find`, `grep` | `cypher-permissions.ts` | checked fs ops; the Claude adapter registers only `write`, `edit`, `ls`, `grep` (CC's `Read` and `Glob` replace `read` and `find`, D3); `apply_patch` stays Pi-only (Codex tools) |
| `subagent` | `pi-agent-squad` + `cypher-host.ts` patch (until D5; now `tools/subagent.ts` on both runtimes, §15.15) | calls `StartSubagent` / `WatchAgentEvents` / `QueueCommand` (`crates/rpc/src/lib.rs:310`) directly; `readOnlyHint: true` |
| `ask_user` | `pi-ask-user` | `request_input` with options, as Pi's dialog |
| `request_permission` | `cypher-permissions.ts:581` | |
| bot tools (28) | `crates/harness/src/pi/bot-tools.ts` | engine `BotTool` RPC; bot runs only |
| `memory`, `search_history`, `read_history` | `crates/harness/src/pi/memory.ts` | engine `MemoryTool` RPC |

`readOnlyHint: true` is set on every tool that must run concurrently (`subagent`, `grep`,
`read_session`, `wait_for_session`, the read-only bot and memory tools). It only lets CC
run them in parallel (3b); it does **not** skip canUseTool, but because CC would treat it as
"safe", every decision for these tools must come from our policy, never CC's heuristics.

**Done in phase 1 (2026-11-26).** The module is `pi-runtime/tools/` (shipped in the Runtime
as `<runtime>/tools/`, beside `policy/`):

| File | What |
|---|---|
| `tool.ts` | the descriptor (`CypherTool`: name, label, description, JSON-schema `parameters`, `promptSnippet`/`promptGuidelines`, `exposure`, `readOnly` → the SDK's `readOnlyHint`, `runtimes` for D3, `pi` = the fields only Pi reads, `handler(args, {signal, progress, toolUseId, chat})`), `fromPiDefinition`, `modelFacing` |
| `checked-tools.ts` | `read`, `write`, `edit`, `ls`, `find`, `grep`, `bash`, `request_permission`: Pi's factories wrapped with the checked operations and Landstrip, as before; the handlers reach the chat only through `CheckedChat` (`permissions()`, `request()`, `branch()`, `shell()`, `factoryContext`). `read` and `find` are `runtimes: ["pi"]` (D3) |
| `pi.ts` | the Pi adapter (`registerPiTools`); `extensions/cypher-permissions.ts` builds `CheckedChat` from the `ExtensionContext` and keeps the `tool_call` gate, fs hook, events and commands |
| `sdk.ts` | the SDK adapter: interface + TODO only (phase 2: `createSdkMcpServer` + `tool()`, JSON schema → zod, `readOnlyHint`, prompt text into the addendum, `CallToolResult`) |
| `ask-user.ts` | `ask_user`'s descriptor, taken from pi-ask-user's own definition. On Pi the tool stays pi-ask-user's registration, untouched: its handler is a whole dialog on Pi's `ctx.ui`, so wrapping it would only re-plumb Pi into Pi; the Claude handler (an `InputRequested`, as Pi's RPC dialog) is phase 2 |

What Pi receives did not change: `tools/pi-registrations.staged.test.mjs` loads the
permission, bot and memory extensions through the staged Pi's own loader and compares every
`registerTool` definition (all fields, the parameters' JSON bytes, prompt text, renderer source
hashes), the commands and the event handlers with `tools/fixtures/pi-registrations-4e75fcf9.json`,
taken from the tree before the module.

**Where each tool ships.** The checked tools, `ask_user`'s descriptor and both adapters ship in
the Runtime. The bot tools (`crates/harness/src/pi/bot-tools.ts`) and memory tools
(`memory.ts`) keep shipping inside the desktop app (`spawn.rs` `include_str!`, written beside
`engine-client.mjs`, loaded with `-e`). They follow the descriptor shape structurally — each
exports its descriptors (`BOT_TOOL_DESCRIPTORS`, `MEMORY_TOOL_DESCRIPTORS`, with `readOnly`
and `handler`) and registers them through a local copy of the Pi adapter's few lines — and do
not import `pi-runtime/tools/`. Importing it would make an app-shipped file depend on the
installed Runtime's layout and version (a desktop on an older Runtime could not load its bot
tools); embedding a copy of the module beside them through the same `include_str!` mechanism
would only be that copy with an extra file to keep in step. Neither side now depends on the
other's version. The Claude driver (phase 2) gets the bot and memory descriptors the same way
the engine hands Pi their files today.

### 6.2 Progress

Cypher tools write progress to an in-process side channel keyed by `tool_use_id`; the
driver turns it into `ToolProgress`. Progress notifications do not reach the model and do
not extend timeouts (3a). A handler learns its `tool_use_id` from
`extra._meta["claudecode/toolUseId"]` (probe a: present on every call, equal to the
`tool_use.id` and to PreToolUse's `toolUseID`); the SDK adapter passes it as the handler's
`toolUseId`. No name+input matching is needed.

### 6.3 Process ownership

`kill -9` of driver + CC orphaned the exec's grandchild (1f, surprise 5). So:

- the engine spawns the driver in its own process group;
- `bash` spawns each command in a new process group and records `(pgid, chat, tool_use_id)`
  in a per-chat pid file under the runtime state dir;
- a call returns when its command's shell exits; what the command started in the
  background (`cmd &`) **survives the call, as on Pi** (owner decision 2026-11-27, which
  reverses phase 2a's "bash kills `cmd &` leftovers at call end"). Its group stays recorded
  (no `exit` line) until nothing in it runs any more; the driver closes the record when it
  sees the group gone (checked every 2 s);
- the driver kills a running call's group on its abort or timeout and the running calls'
  groups on interrupt; background jobs are killed only when the chat's driver closes, for
  any cause (`close` frame, Stop, idle close per D9, SIGTERM/SIGINT/SIGHUP), each reported
  in a `reaped` frame;
- on driver exit (any cause) and at engine boot, the engine kills every recorded group
  that is still alive and was started by that driver: its leader still runs with the
  recorded start time (against pid reuse), or its leader is gone and the group still has
  members, which are that call's background jobs (a pid is never handed out while a group of
  that id exists); then emits `reaped`;
- a resumed turn sees CC's synthetic "interrupted" tool_result, which is the truth.

The same sweep is worth applying to Pi's bash; it is not required for parity.

### 6.4 Subagents as child chats on any runtime

The `subagent` tool asks the engine for a child chat (`StartSubagent`), exactly like
`pi-runtime/patches/pi-agent-squad-cypher-host/cypher-host.ts`. The child's runtime comes
from its own model (a Claude-subscription model → Claude runtime, else Pi), so a Claude
parent can run a Pi child and the reverse. Profiles (`agents/<name>.md`,
`crates/engine/src/pi/subagents.rs`) keep their format; their `tools` names map through the
same table as §4. The `ChildChat` metadata (`crates/proto/src/entities.rs:44`) and the
inspector stay as they are.

**Built in phase 2b (driver side):** `pi-runtime/tools/subagent.ts`, offered on `claude`
only, `readOnly` (so `readOnlyHint` and two calls run side by side). It runs the child
through `spawnCypherHostedSubagent` from the cypher-host patch module itself (the Runtime now
ships it at `patches/pi-agent-squad-cypher-host/cypher-host.ts`), with pi-agent-squad 0.9.0's
parameters (model-options patch included) and result texts. Profiles are read from
pi-agent-squad's `agents/` and `<agentDir>/agents` as pi-agent-squad reads them, and their
`model`, `thinking`, `tools` and prompt go to `StartSubagent` as written; no runtime is
named, so the child's first run is routed by its model like any run (a `claude-bridge/*`
model becomes a native chat with the flag on, anything else stays on Pi). A requested model
must be `provider/model` (Pi's rule when it has no registry; the driver has none); a
thinking-only call keeps the parent's model as `claude-bridge/<id>`, as Pi keeps its own.
`async: true` returns pi-agent-squad's "Started background subagent …" at once; the
result comes back as `[background subagent done] …` / `[background subagent error] …`, pushed
into CC's input at default priority (folded into a running turn, a turn of its own when
parked; `Driver.deliver`), and kept out of the judge's conversation since it is not the
owner's words. Differences from Pi, for now: no `send_message`/`reply_message` channel between
parent and children (that sentence is left out of the description); no local fallback when
the engine is unreachable (the call fails); a background run lives in the driver, so an idle
close (D9) or Stop of the parent ends its watch and the result is not delivered (Pi keeps a
recovery outbox); and a **Claude** child does not apply its profile yet (the Rust Claude
harness ignores the child run env's prompt and `tools`; the mapping of profile tool names
through §4's table belongs there).

Pi moves to the same `subagent` tool after phase 4 (D5, decided 2026-11-26), so Pi
parents also start child chats through the Cypher tool and `pi-agent-squad` with its
four patches can be deleted (§11). Until then Pi parents keep `pi-agent-squad`.

**Done (D5, refactor step 4, §15.15):** one tool, two adapters. `tools/subagent.ts` carries
everything pi-agent-squad and its patches gave (profiles, model options, background runs and
their outbox, the inspector's board, the messaging channel, the delegation section, the
commands' text); Pi registers it through `extensions/cypher-subagents.ts`, the Claude driver
through `tools/sdk.ts`. The squad and its patches are deleted. The differences listed above for
the Claude runtime, where they remain, are in §15.15's open items. Since §15.16 a Claude parent
has the messaging channel and the commands too (`claude-driver/subagents.ts`, the driver's
adapter), and a Claude child the child's messaging tools.

## 7. The prompt addendum

`systemPrompt: {type: "preset", preset: "claude_code", append}`. `append` is built by the
engine in the same order Pi's addendum uses, and kept byte-stable across turns (cache):

1. what the chat renders (`crates/harness/src/pi/chat-rendering.ts`) and file-reference
   rules (`pi-runtime/extensions/cypher-file-references.ts`);
2. tool notes: the shell is `bash` (Cypher's), files are written with Cypher's tools,
   delegation goes through `subagent`; the delegation section (`tools/subagent.ts`
   `delegationSection`: the guard, or the orchestrator prompt; since §15.15, placed after the
   tools' addendum, none in a child chat; a later `/orchestrate on|off` reaches the model as a
   note ahead of its next message, §15.16);
3. context files: the cwd's `AGENTS.md` / `CLAUDE.md` and the agent dir's, never an
   ancestor's, never `CLAUDE.local.md` — CC loads none itself under `settingSources: []`,
   so Cypher passes Pi's list (the rule of `pi-coding-agent-cwd-context-files.mjs`);
4. the owner's system prompt (see [System prompt](../features/system-prompt.md));
5. `RunHostContext::appended_prompt()` (`crates/harness/src/lib.rs`): profile prompt (child,
   bot, memory pass) then the memory section;
6. `/explain` and other per-chat modes, when on.

Built in the commands plan's step 5 ([commands.md](commands.md) §11), by the driver rather
than the engine, and in Pi's order rather than this list's: `FILE_REFERENCES`, the chat-rendering
block, the owner's (or a profile's) prompt with the memory section, the tool notes, the
delegation section, the `/explain` block, then the context files as Pi's `<project_context>`
section (`pi-runtime/features/prompt-blocks.ts` `claudeAppend`). Until then items 1, 3 and 6
were missing on Claude chats (commands.md §1.2).

### 7.1 Translation and Fast mode (ported in phase 2, D8)

Both are ported in phase 2, so a Claude chat offers them from the first flagged build
(D8, decided 2026-11-26; this reverses the earlier recommendation to hide them on Claude
chats until a later port).

- **Translation** (`pi-runtime/extensions/cypher-translation.ts`) becomes a runtime-neutral
  module behind a host adapter, like the policy (§5.1). Its Pi hooks map onto driver
  points: `input` → before the driver pushes the `SDKUserMessage` (the uuid stays
  Cypher's; the original text goes to the chat's sidecar, the job of the
  `cypher-translation-input` entry that `crates/harness/src/pi/fork.rs` reads);
  `message_end` → the end of the final `assistant` message; `tool_call`/`tool_result` →
  the `ask_user` handler. Status frames (`ctx.ui.setStatus`) leave as the same
  `AgentEvent`s the Pi harness turns them into, and keep streaming, so the turn is never
  silent long enough to be parked. The translation model call goes through the adapter's
  `complete` (§5.1).
- **Fast mode** (`pi-runtime/extensions/cypher-fast-mode.ts`, GPT priority tier today) on a
  Claude chat turns on Claude Code's own fast mode for models that support it. The chat's
  toggle state and the workspace request (`CYPHER_FAST_MODE`) keep their meaning; the
  state lives in the sidecar, and the engine's `/` menu
  (`crates/engine/src/pi/session_modes.rs`) reads it from there for Claude chats. The SDK
  switches it per session with the flag-tier settings overlay: `settings: {fastMode: true}`
  at start, `Query.applyFlagSettings({fastMode})` live (the wire's `level {fastMode}`); init
  and every `result` report `fast_mode_state` (`off`/`cooldown`/`on`) and
  `fast_mode_disabled_reason`, and each API call's usage has `speed` (probe e). Only some
  models support it (`supportedModels()[].supportsFastMode`: Opus 5.5, Fable 5.2, Opus 5,
  Opus 4.8; not Sonnet 5.5 or Haiku 5.5). On the owner's account it stayed `off` with
  `extra_usage_disabled` even on Opus 5.5: fast mode needs extra usage enabled on the
  account. The driver shows that reason as a `Notice` when the owner turns it on, and the
  `/` menu offers the toggle only for models that support it.

**Ported in phase 2b (2026-11-27).** Both are one module each under `pi-runtime/features/`
(`translation.ts`, `fast-mode.ts`, shipped as `<runtime>/features/`), with two thin adapters:
the Pi extensions (`extensions/cypher-translation.ts`, `extensions/cypher-fast-mode.ts`: the
`ExtensionContext` as the module's host, behaviour unchanged, every earlier test passes as
is) and the driver's (`claude-driver/translation.ts`, `claude-driver/fast-mode.ts`).
Translation's host is `TranslationHost` (model, session id, notify, `status(key, frame)`,
`appendEntry`, `models`); on a Claude chat `status` becomes the very `translation` /
`inputTranslation` AgentEvent the Pi harness makes of Pi's `setStatus` (its `status_event`
rules, pinned by `agent-events-v1.json` `sideBand`), so Rust passes it through. The driver
takes CC's per-block `assistant` messages as one API message (at its first `tool_use`, else at
the turn's `result`) and holds the turn's `Done` until every frame has left. The translation
model is the settings' `provider/model`: `claude-bridge/<id>` runs as a one-off tool-less
`query()` on the owner's login (streamed through `includePartialMessages`), any other through
Pi's own model runtime built from the agent dir's `auth.json` / `models.json` /
`models-store.json`, with the bundled provider packages (NewAPI, Devin) registered through Pi's
loader (`claude-driver/models.ts`). Fast mode keeps Pi's state entries in the chat's sidecar;
start config `fastMode` is the run's request (`null`: none, Rust sends `null` now), `/fast` and
`level {fastMode}` toggle through `applyFlagSettings`. Details and what is not verified:
§15.5.

## 8. Handoff: model switch and host change

A chat's transcript truth lives in one runtime, so changing class is a **one-time
handoff**, never a live translation of transcripts:

- **When:** the owner picks a model of the other class; a chat moves to another device
  ([Moving sessions](../features/session-migration.md)) whose runtime cannot resume the
  file; a legacy `claude-bridge` chat is sent to after phase 4; a legacy (unmarked)
  `claude-code` chat is sent to (D1).
- **What** (D7, decided 2026-11-26): the engine builds a verbatim brief from the doc (the
  source of display truth): the user messages and final answers verbatim, tool calls as
  their one-line chips, the live plan, open questions. Only when that exceeds the budget is
  the older part replaced by a model-written summary, reusing the
  [Context recovery](../features/context-recovery.md) machinery; the latest turns stay
  verbatim. It opens a fresh session on the target and prefixes the brief to the next user
  message as hidden context.
- **Record:** the chat row keeps the old session id per runtime, and the doc gets a
  `Notice` "Continued on Pi from the earlier conversation" ("… from a summary of the
  earlier conversation" when the model summary was used). Switching back
  resumes the old session and hands off only what happened since.
- Host change between two Claude-runtime devices may copy the CC transcript instead
  (cheap, lossless) once phase 3 verifies CC resumes it under another cwd; the CC store is
  cwd-keyed, like the `harness_session_cwd` guard (`crates/proto/src/entities.rs:179`).

## 9. Multi-device

- **Steer and answers from iOS / other desktops** already arrive at the host engine
  (`QueueCommand` → mailbox → `SteerMessage`; answers → `request_input`). The Claude runtime
  consumes the same `RunControls`, so nothing changes on clients.
- **Fork mapping:** Cypher's user entry ids are UUIDs (`crates/engine/src/util.rs:17`,
  iOS `UUID()`), and the uuid we set on `SDKUserMessage` becomes the transcript uuid (4c), so
  user messages need no table. Per turn the driver records the last assistant uuid (where
  `user_message_uuid` = ours) in the chat's runtime state. "Fork before message *m*" =
  `forkSession(upToMessageId: m)`; "edit turn *n*" = `resumeSessionAt: <turn n−1 last
  assistant uuid>, forkSession: true`. A fork re-maps every CC uuid, so the new chat keeps
  its own map. `PiSessionForkRequest` (`crates/proto/src/session_fork.rs:167`) gains a
  runtime-neutral sibling keyed by message id (additive).
- **Old clients:** new behaviour reaches them only as existing shapes. No new `ToolCall`
  variant: shipped desktops decode the tool part with the strict serde enum, so a new
  `kind` would not decode; new tools ride `Unknown {name}` (rendered as a generic tool chip
  by desktop and by iOS's `default: "Tool"`, `apps/ios/Cypher/Transcript/ToolChipContent.swift`)
  until a client knows them. The chat's harness id must also decode on 0.4.7, so Claude
  chats revive `claude-code` (D1, decided 2026-11-26): every shipped client decodes it
  (`crates/engine/src/registry.rs:22` lists it as retired, so legacy chats still load). An
  additive new/legacy marker on the chat row tells a native-SDK `claude-code` chat from a
  legacy one; old clients ignore it, newer code dispatches only marked chats to the
  Claude runtime and treats unmarked ones as legacy (hand off on next send, §8).
- **Versioning:** the driver reports its wire version in `ready`; the Rust side refuses an
  unknown major. The Runtime's `release.json` min-app gate covers the bundle.

## 10. Sessions on disk

- CC transcripts (D2, decided 2026-11-26; settled by probe d; the fallback **accepted by the
  owner 2026-11-27**): in CC's default `~/.claude/projects/<cwd>/<id>.jsonl`, so native chats
  also show in `claude --resume` on that machine. This is the decision's fallback. A Cypher-owned `CLAUDE_CONFIG_DIR` keeps the transcript there and resumes by id
  there (and only there), but Keychain OAuth does not follow it: the session reported
  `apiKeySource: "none"` and answered "Not logged in · Please run /login" (CC keys its
  Keychain item to the config dir). `persistSession: false` writes nothing (no resume);
  `sessionStore` (alpha) only mirrors entries to an adapter after CC's local write, so
  neither moves the transcript. A Cypher-owned dir would need its own `/login` there, a
  one-time owner step not taken in phase 2a. The wire keeps `start.config.configDir` (null
  today) and the chat's runtime state records where its transcript is, so deletion, fork and
  host-change copy look there and the switch needs no wire change.
- Deleting or archiving a chat deletes its transcript with `deleteSession` — the job the
  bridge's session-cleanup patch did for mirrors, but for one file the driver owns, with no
  late-writer race: the engine deletes only after the driver and its CC child have exited.
- Per-chat runtime state (uuid map, policy sidecar, pid file) sits next to it. The policy
  sidecar (`<id>.cypher.jsonl`, the library's custom entries, §5.1) follows a fork as Pi's
  session fork carries custom entries: a driver started with `resume` + `forkSession`
  copies the parent's sidecar to the fork's new session id at init (phase 2b), whole (Pi
  copies the entries up to the fork point; the sidecar's grants and notes are chat-wide).

## 11. What gets deleted, and when

| Item | Deleted in | Condition |
|---|---|---|
| `pi-claude-bridge` and `pi-web-search-claude-bridge` packages | phase 4 | no chat on `claude-bridge/*` without a completed handoff path |
| patches `pi-claude-bridge-context-files`, `-response-model`, `-session-cleanup`, `-web-search`, `pi-web-search-claude-code` (+ staged tests) | phase 4 | with the packages |
| the boundary-race fix (PR #92, shipped in Runtime 1.5.2.6) | phase 4 | it lives in `pi-claude-bridge-session-cleanup.mjs` and its staged test, so it goes with that patch (D6 moot) |
| `claude-bridge` special cases in Rust/Swift (`crates/engine/src/pi/providers.rs`, `web_search.rs`, `crates/harness/src/pi/models.rs`, `apps/ios/Cypher/Models/HarnessCatalog.swift`, …) | phase 4 | |
| `pi-agent-squad` + its four patches (`cypher-host`, `model-options`, `permission-tool`, `prompt-options`) | after phase 4 (**done**, refactor step 4, §15.15) | once Pi also uses the Cypher `subagent` tool (D5, decided: Pi moves after phase 4, §6.4) |
| `crates/harness/src/pi/bot-tools.ts`, `memory.ts` as separate extensions | phase 1 | folded into the shared tool module |

Pi itself, its file-tool patches (`grep-spawn-hook`, `codex-tools-permissions`,
`cwd-context-files`), `pi-ai-response-model` and every model provider stay.

**Done in phase 4b (2026-11-27, refactor step 3, §15.14):** the two packages (and
`cc-session-io`, which only the bridge pulled in), the five patches, the staged suites
`session-cleanup` and `web-search` (the `response-model`, `context-files` and squad
`prompt-options` suites keep their Pi halves), their packaging steps, and the Rust/Swift
special cases: the curated-package rows, the `claude-bridge.json` CLI sync, the
web-search fallback (`crates/engine/src/pi/web_search.rs`, the desktop control,
`WebSearchFallbackSettings`; its two RPCs answer older desktops with the reason), Pi
discovery waiting for a `claude-bridge` provider, and the "Run Claude models natively"
switch. What replaced what: the Claude runtime's own model list
(`pi-runtime/claude-driver/models.json`) for the bridge's catalogue rows; Claude Code's
WebSearch on Claude chats and Pi's own `pi-web-search` on Pi chats for the fallback; one-off
Agent SDK queries (`features/claude-one-off.ts`) for Pi helpers set to a Claude model; the
Claude runtime for every `claude-bridge/<id>` pick. The provider id `claude-bridge` stays as
the wire name of the Claude subscription's models, which every shipped client knows.
`pi-agent-squad` and its patches are the next step's.

**Done in refactor step 4 (2026-11-27, §15.15):** `pi-agent-squad` 0.9.0 (and `pi-compact-ui`,
which only it pulled in), its four patches and their staged suites, and its curated-package row
in the engine; Pi's subagents are the shared tool (`extensions/cypher-subagents.ts`).

## 12. What step 1 changed in the design

| Step-1 result | Assumed before | Design now |
|---|---|---|
| 2a **partial**: canUseTool never fires for Read/Grep inside cwd, including a secret file | canUseTool is the single policy point | PreToolUse is the entry point for every call; `ask` routes into canUseTool for owner waits (§5.2) |
| 2c + hook test: canUseTool waits 10.5 min; PreToolUse only tested to 75 s | either callback can wait | hook decides fast; all owner waits live in canUseTool |
| 2b: rewrites work but the model notices | silent rewrites are fine | prefer deny-with-reason; a rewrite is announced; Artifact's `__artifact*` keys force input spreading |
| 3b **partial**: two MCP calls in one message ran serially | parallel subagents for free | `readOnlyHint: true` on every concurrent tool, and policy must not lean on CC's read-only heuristics (§6.1) |
| 1f leak: `kill -9` orphaned the exec grandchild | the SDK cleans up | engine-owned process groups, pid file, sweep on exit and boot (§6.3) |
| 1f: CC inserts synthetic entries on resume / interrupt | transcript holds only real turns | mapper drops/labels them; fork map tolerates them |
| 1d: interrupt ends as `error_during_execution` | an "interrupted" result | driver tracks its own interrupt to emit `Done {Interrupted}` |
| surprise 6: `system/init` every turn | once per process | `SessionStarted` only on the first |
| surprise 1: claude.ai connectors load despite `settingSources: []` | `settingSources: []` isolates | `ENABLE_CLAUDEAI_MCP_SERVERS=false` + `disableClaudeAiConnectors` always; init's tool list is checked against the allowlist and a stray tool fails the start |
| 5a: Artifact is `sdk_default_off`, adds two tools, delete is separately gated | Artifact is just a built-in | on (D4): `CLAUDE_CODE_ARTIFACT=1` + `_DELETE=1`, `disallowedTools` for the extras, every publish and every delete asks the owner through the floor |
| 4c: our `uuid` becomes the transcript uuid | a Cypher↔CC uuid table | no table for user messages; only last-assistant uuids are stored (§9) |
| 3a: progress notifications don't reach the model or extend timeouts | MCP progress for live output | Cypher's own side channel for `ToolProgress`; explicit server `timeout` only if a cap is wanted |

## 13. Build plan

Each phase ships alone; phases 1–3 change nothing for a user who has not turned the flag on.

| Phase | Ships | Flag | Tests | Size | Risks |
|---|---|---|---|---|---|
| **1. Extract policy service + Cypher tools; Pi uses them** | `pi-runtime/policy/` package and the shared tool module; the Pi extension and `bot-tools.ts`/`memory.ts` become adapters. No behaviour change | none (refactor) | all `test` and `test:staged` suites unchanged; new parity suite (Pi adapter only so far, fake-SDK adapter stubbed); `tool-kinds-v1.json` for Pi names | ~1–1.5 weeks; mostly moves, ~1.5k lines of adapters/tests | a silent behaviour change in the move (mitigated by the replay suites and a before/after eval run); bundle layout change needs a Runtime release |
| **2. Claude runtime behind a flag** | Node driver (~1.5k lines TS), `crates/harness/src/claude/` (~1k Rust), registry entry reviving `claude-code` (D1), picker group "Claude subscription", additive proto (neutral fork request, new/legacy harness marker), `agent-events-v1.json` (written in phase 2a), transcripts in `~/.claude` (D2's fallback, §10), Artifact on (D4); translation and Fast mode ported (§7.1, D8: translation module behind a host adapter, ~0.5k lines of adapter + tests) | Settings → Agents → "Run Claude models natively (beta)", off; dev env override | driver unit tests against a fake `query()`; Rust tests with a scripted driver (as `crates/harness/tests/pi.rs` scripts pi); parity suite through the fake-SDK adapter; `cypher-translation`/`cypher-fast-mode` tests run through both adapters; a manual live smoke reusing the step-1 experiments | ~3–4 weeks (was ~2–3 before D8 moved translation and Fast mode in) | SDK/CLI version drift (pin the SDK in the bundle); translation frames keeping a Claude turn audible; fast mode gated by the account (`extra_usage_disabled`). Resolved by phase 2a's probes (§15.1): `tool_use_id` correlation, steer boundary, config dir, the Fast mode switch |
| **3. Parity + dogfood** | handoff (§8), fork/edit on Claude chats, host-change copy, subagents across runtimes, old-client checks on 0.4.7 desktop + iOS 48 | flag on for the owner's devices | live eval `--runtime claude`; a parity checklist per feature (steer from iPhone, answer from iPhone, fork, edit, compact, interrupt mid-tool, kill -9 + resume, 15-min exec, 2 parallel subagents, translation, Fast mode, Artifact publish ask, idle close + resume) | ~2 weeks of use, fixes as found | gaps only real use finds (rate limits, compaction, long chats); model notices policy behaviour differently |
| **4. Default + delete the bridge** | flag defaults on; `claude-bridge/*` chats hand off on next send; §11 deletions | flag kept one release as an escape hatch, then removed | the suites minus bridge staged tests; release checklist | ~1 week + one release cycle | a bridge-only feature someone relied on; Runtime + desktop + iOS must ship together (min-version gate) |

**Phase 1 delivered (2026-11-26, branch `cypher/runtime-redesign-phase1`, unreleased):** the
policy library in `pi-runtime/policy/` behind `policy/host.ts` (§5.1); the shared tool module
`pi-runtime/tools/` with its Pi adapter, the SDK adapter stubbed (§6.1); bot and memory tools as
descriptors in the app-shipped files (§6.1, "Where each tool ships"); `tool-kinds-v1.json` for
Pi names, checked by cypher-harness (§4); the parity suite's Pi half on `policy-calls-v1.json`
(§5.3). Replay before/after identical; registrations byte-identical. Shipping it needs a Runtime
release (the bundle gains `policy/` and `tools/`); the desktop's bot-tools.ts and memory.ts
changed only in shape and go out with the next desktop release, with no version dependency
between the two. Left for phase 2: the SDK adapter, the fake-SDK half of the parity suite, the
`runtime: "claude"` rows of `tool-kinds-v1.json` and the iOS chip test that runs it.

**Phase 4a delivered (2026-11-27, refactor step 2, unreleased):** the flag defaults on, the
switch stays as the escape hatch, and Claude chats move on their next send; shipping needs
Runtime, desktop and iOS in a set order (§15.13). The §11 deletions are phase 4b.

**Phase 4b delivered (2026-11-27, refactor step 3, unreleased):** the §11 deletions, and the
switch with them: §13's "keep the switch for one release" and "delete the bridge in phase 4"
cannot both hold in one release, so they are two release points. Integration sha `522e81d4`
(end of 4a) keeps the bridge and the switch; 4b removes both, for the release after it (or
the owner ships 4b directly). Version gates and the rest: §15.14.

## 14. Owner decisions

D1–D9 were DECIDED by the owner on 2026-11-26; D10 and the D2/D4 follow-ups on 2026-11-27. "Reverses" marks where the decision is
the opposite of the step-2 recommendation; the sections named are written to follow it.

| # | Question | Decision (2026-11-26, owner) | Sections |
|---|---|---|---|
| D1 | Harness id for the Claude runtime: revive `claude-code` (decodes on every shipped client; `crates/engine/src/registry.rs:22` lists it as retired) or add a new id (fails to decode on 0.4.7 desktops) | **DECIDED: revive `claude-code`, plus a new/legacy marker** so newer code tells a revived native-SDK `claude-code` chat from a legacy one | §8, §9, §13 |
| D2 | Where CC transcripts live: the owner's `~/.claude/projects` or a Cypher-owned store | **DECIDED: a Cypher-owned directory; fall back to `~/.claude` if OAuth fails there.** Phase 2a: OAuth fails there (probe d), so the fallback `~/.claude` applies. **The owner accepted the fallback on 2026-11-27**: transcripts stay in `~/.claude`, and native chats also show in `claude --resume` | §3, §10, §13 |
| D3 | `Grep`/`Glob`: CC built-ins (model knows them; only input-level policy, ripgrep reads every file under the path) or Cypher's `grep`/`find` (fs-checked, sensitive files excluded) | **DECIDED: Cypher's `grep`; CC's own `Read` and `Glob`** | §4, §5.3, §6.1 |
| D4 | CC's Artifact (publishes to claude.ai, outward-facing) next to Cypher's own in-chat artifacts | **DECIDED: on. Every publish and every delete asks the owner through the permission floor** (delete amended by the owner 2026-11-26; it was "allowed"; reaffirmed 2026-11-27, "删除要问": the delete asks even with permission control off or at Full access). Reverses the recommendation (off by default) | §3, §4, §12, §13 |
| D5 | Should Pi move to the Cypher `subagent` tool too, so `pi-agent-squad` and its four patches can go | **DECIDED: yes, after phase 4.** **Done** in refactor step 4 (2026-11-27): Pi registers the shared tool, the squad and its patches are deleted | §6.4, §11, §15.15 |
| D6 | Release the bridge's boundary-race fix now, or wait for phase 4 | **Moot:** the fix shipped as PR #92 in Runtime 1.5.2.6; it goes with the session-cleanup patch in phase 4 | §1, §11 |
| D7 | Handoff brief: verbatim doc digest only, or also a model-written summary | **DECIDED: verbatim handoff, plus a model-written summary when over budget** | §8 |
| D8 | Translation and Fast mode on Claude chats in phase 2 | **DECIDED: port both in phase 2.** Reverses the recommendation (hide them on Claude chats until ported) | §7.1, §13 |
| D9 | Claude-runtime cost of a parked chat (driver + CC child, a few hundred MB): close after idle like Pi, or keep warm | **DECIDED: close the SDK session after idle, like Pi**; resume is ~0.3 s | §3 |
| D10 | (2026-11-27) A `cmd &` started by the Claude runtime's `bash`: killed when the call ends (phase 2a) or kept, as on Pi | **DECIDED by the owner 2026-11-27: it survives the call, as on Pi.** Its group stays in the per-chat pid file and is killed only when the chat's driver closes (any cause) or by the engine's boot/exit sweep. Reverses phase 2a's behaviour | §6.3 |

## 15. Not verified yet

Carried from RESULTS.md "Not run", plus what this design adds, minus what phase 2a answered
(§15.1):

- `kill -9` mid-generation (expected loss: unflushed text);
- `shouldQuery: false` on injected messages (append without a turn; not needed by the
  driver so far);
- whether the translation model (configured from Pi's catalogue) is reachable from the
  driver's `complete` adapter (D8);
- fast mode actually `on`: the owner's account reports `extra_usage_disabled`, so the
  switch was seen only as accepted, never serving;
- a one-time `/login` into a Cypher-owned `CLAUDE_CONFIG_DIR` (would allow D2's first
  choice; not tried, it needs the owner at the keyboard);
- resuming a copied transcript under another cwd (host change);
- the deleted artifact URL, fetched afterwards;
- latency with Cypher's own extensions loaded on the bridge side.

### 15.1 Resolved in phase 2a (2026-11-26)

Live probes on the owner's subscription, `prototypes/claude-runtime/experiments/e7-phase2.ts`,
logs in `~/.cypher-development/runtime-redesign/phase2/e7-<probe>/`; details in RESULTS.md
"Phase 2 probes".

| Question | Answer | Changed |
|---|---|---|
| a. How a Cypher tool handler learns its `tool_use_id` | `extra._meta["claudecode/toolUseId"]`, equal to `tool_use.id` and PreToolUse's `toolUseID`; no name+input matching | §6.2 |
| b. Does a PreToolUse `allow` skip CC's own canUseTool prompt | yes: Read outside cwd, WebFetch and an MCP tool ran with no canUseTool call; with `{}` the MCP tool still went to canUseTool | §5.2 (hook always answers; canUseTool only for `ask`) |
| c. PreToolUse waits beyond 75 s | a 150 s wait was honoured (no matcher `timeout`), the tool ran right after | §5.2 |
| d. `CLAUDE_CONFIG_DIR` / `sessionStore` / `persistSession` and Keychain OAuth (D2) | a Cypher-owned config dir holds and resumes the transcript, but OAuth fails there ("Not logged in"); `sessionStore` only mirrors, `persistSession: false` disables resume; so D2's fallback `~/.claude` | §3, §10, §14 D2 |
| e. Fast mode per session | `settings.fastMode` at start, `applyFlagSettings({fastMode})` live; `fast_mode_state`/`fast_mode_disabled_reason` on init and result; Opus 5.5/Fable 5.2 support it, Haiku/Sonnet 5.5 do not; the owner's account says `extra_usage_disabled` | §7.1, wire `level` |
| f. When a folded steer starts the next assistant message; `priority` | `command_lifecycle started` for the steer's uuid, right after the running tool's result, ~1 s before the next `message_start`; `priority: "now"` cancels the running tool and turn and runs the steer as its own turn, so the driver never sets it | §2.1, §3, wire notes |

### 15.2 Phase 2a delivered: the Rust side (2026-11-26)

On `cypher/runtime-redesign-phase2` (commit only):

- `crates/harness/src/claude/` (`ClaudeHarness`, harness id `claude-code`): spawns
  `node <runtime>/claude-driver/main.mjs` (`<runtime>` = `pi-runtime/current`, Node =
  `<runtime>/bin/node`; `CYPHER_CLAUDE_DRIVER` overrides the entry point for dev) in its own
  process group, with a Pi child's per-chat env plus `CYPHER_PERMISSION_LEVEL_FILE` and
  `CYPHER_CLAUDE_PID_FILE` (`<device root>/claude-runtime/<chat>/pids.jsonl`, §6.3). Handshake,
  pass-through of event lines (Pi's ToolResult cap and ToolProgress throttle), `policyAsk` →
  `request_input` → `answer`, steering → `send`, interrupt → `interrupt` then group
  SIGTERM/SIGKILL, `close` when the mailbox closes while parked (D9), `apply_level` → `level`
  frame, crash → Error + Done {errored} with the last session id. The pid-file sweep runs when
  a driver exits and at engine boot, guarded by the leader's start time.
- The driver maps tool calls; Rust keeps the same table as `claude_typed_call`, checked
  against every `runtime: "claude"` row of `tool-kinds-v1.json`. `agent-events-v1.json` is
  decoded on the Rust side too (`crates/harness/src/claude/tests.rs`).
- D1: `Chat.runtime = "claude-sdk"` (additive) marks a native chat. The registry's
  `claude-code` slot is hidden (never listed, enabled or toggled). Flag: Settings → Agents →
  "Run Claude models natively (beta)" (`claudeNative` in `harness-prefs.json`, off by default;
  `CYPHER_CLAUDE_NATIVE=1/0` overrides; RPCs `GetClaudeNative`/`SetClaudeNative`). Routing
  (`registry::route_claude_native`): a marked chat runs on `claude-code` with the CC model id;
  with the flag on, a chat's first run on Pi with a `claude-bridge/<model>` pick becomes a
  marked `claude-code` chat with model `<model>`; an unmarked `claude-code` chat stays retired.
- Left for 2b/3: the picker group (Claude chats show the bare CC id meanwhile), forks and side
  chats of a native chat (they start unmarked), handoff.

### 15.3 Phase 2a live smoke (2026-11-26)

Private dev instance `claude-native` (real Pi harness, staged Runtime 1.5.2.6 with this
branch's driver, `CYPHER_CLAUDE_NATIVE=1`, Haiku 5.5 on the owner's subscription); shots in
`~/.cypher-development/runtime-redesign/phase2/shots/`.

- Seen on screen: streamed text and thinking (thinking only after `--thinking-display
  summarized`: CC asks the API for `omitted` by default, so every thinking block arrived
  empty), a minute-long bash run, an edit and its diff (the turn's changes, as on Pi), a floor
  ask answered from the UI (secret upload, Deny), WebSearch + WebFetch, Artifact publish and
  delete each asking (Allow once; the delete's tool result confirms it), a steer folded into
  the running turn, Stop, and a restart of engine + UI followed by a send that resumed the
  same CC session id.
- Permission control was off on a fresh device at the time (`permissions.json` without
  `enabled: true`; on by default since December 2026, permission-control.md): then the driver enforces nothing, exactly as Pi without the extension; a secret upload ran
  unasked until it was switched on in Settings → Permissions. The driver reads the switch at
  its start, so a running native chat takes it at its next driver start (Stop or restart).
- Live bash output: the driver emits ToolProgress (4 ticks seen on its stdout) and the doc
  fold keeps `Tool.progress`, but the desktop transcript renders no progress for any harness
  (`crates/ui/src/transcript/rows.rs` `tool_item` ignores it); Pi chats show the same.
- Stop ends the run and the driver (by design, as Pi's run); the next send respawns it with
  `resume`.
- First token (QueueCommand → first TextDelta over `WatchAgentEvents`, Haiku 5.5, reasoning
  low): cold (first send after an engine restart) native 2.55–2.74 s vs bridge 2.72–3.14 s;
  warm native 0.80–0.89 s vs bridge 1.21–1.63 s.

### 15.4 Phase 2b step 1: driver (2026-11-27)

On `cypher/runtime-redesign-phase2b` (commit only):

- Background jobs survive the call (D10, §6.3): `claude-driver/pgroups.ts` keeps a returned
  call's group recorded while it has members, closes the record when it ends (2 s check),
  kills running calls' groups on interrupt and every group on close / SIGTERM; the Rust sweep
  (`crates/harness/src/claude/reap.rs`) now also kills a group whose leader is gone but which
  still has members (before, it skipped any group whose leader had exited, so a crash would
  have leaked the background job).
- `subagent` (§6.4), built as described there.
- `ask_user` (§6.1): pi-ask-user 0.17.2's whole schema (the `questions` batch, `allowComment`)
  and its RPC dialog flow, ported to `tools/ask-user.ts` (`askUserDialogs`); each stage is one
  `policyAsk` with exactly the question the Pi harness builds from Pi's `select` / `input`
  (`Optional comment` / `Your answer` headers), so clients show their Pi dialog unchanged.
  `allowComment` defaults as pi-ask-user's (call, `PI_ASK_USER_ALLOW_COMMENT`,
  `<agentDir>/ask-user.json`).
- Fork: a driver started with `resume` + `forkSession` copies the parent's policy sidecar to
  the fork's session id at init (§10). The engine does not start native forks yet (Rust sends
  `forkSession: false`; forks of a native chat start unmarked, §15.2), so this is the
  driver's half.
- Artifact delete asks at Full access with permission control off (D4, unit-tested).

### 15.5 Phase 2b step 2: translation and Fast mode on Claude chats (2026-11-27)

On `cypher/runtime-redesign-phase2b` (commit only), per D8 and §7.1:

- **One module, two adapters.** `pi-runtime/features/translation.ts` holds all of
  `cypher-translation.ts` (moved, `ExtensionContext` replaced by `TranslationHost`);
  `features/fast-mode.ts` the model rules, state formats, start rules and a `FastModeSwitch`.
  The Pi extensions re-export the module and wire Pi's hooks to it. The harness-level
  translation cases and the fast-mode state cases run through both adapters (`(pi)` /
  `(claude)` twins in `extensions/cypher-translation.test.mjs` and
  `extensions/cypher-fast-mode.test.mjs`); `claude-driver/modes.test.mjs` drives the driver
  with a fake `query()`; `claude-driver/models.staged.test.mjs` runs the translation model
  through the staged Pi's model runtime.
- **Driver points.** `input`: `send` translates before the push (prompts keep their order;
  `interrupt` and `answer` do not wait behind it; a prompt still being translated when the
  owner stops is dropped); the translated text is what CC and the judge read, the original
  stays in the transcript, `cypher-translation-input` goes to the sidecar. `message_end`: CC's
  per-block messages grouped by `message.id`; a statement beside a tool call is translated
  in the background from its first `tool_use`, a final answer at the `result`. `agent_end`:
  the `result`'s lines (Usage, ContextUsage, Done) wait until the answer's frames and the
  step translations have left (an interrupted turn abandons the steps, whose last frame puts
  the statement back). `ask_user`: the tool's handler is wrapped (question shown translated,
  answer mapped back), as `tool_call` / `tool_result` on Pi. Notices are `Notice` events.
- **The translation model.** Verified against fakes and the staged Pi (not against a real
  provider): a `models.json` provider with its key in `auth.json` streams through Pi's model
  runtime with that key (local OpenAI-compatible server). A NewAPI gateway saved through the
  Runtime's provider helper is registered from its bundled extension, but its stored
  catalogue is restored (`refresh({allowNetwork:false})`, as a Pi session does) only on a
  1.5.2.5 stage: on this branch's 1.5.2.6 stage `find` returns nothing (cause not found; the
  staged test is a `todo`), so **a NewAPI translation model is not reachable from a Claude
  chat yet**. `claude-bridge/<id>` goes through a
  one-off `query()` (fake query: options, streamed partials, error result). The model runtime
  is built once per driver and waited for at most 10 s at start. Providers that only a
  non-bundled Pi package registers are not reachable from a Claude chat.
- **Fast mode.** What the driver sends is tested with a fake `query()`: `settings.fastMode`
  at start (the request, else the sidecar's last toggle, else the agent default), `/fast` as a
  prompt toggles through `applyFlagSettings` and answers the turn itself (TextDelta + Done; a
  notice while a turn runs), `level {fastMode}` sets it (a change is recorded and told; a model
  whose `supportedModels()` entry lacks `supportsFastMode` is named in a warning), and
  `fast_mode_state` / `fast_mode_disabled_reason` from init and every result become one
  warning per reason while the switch is on. **The live switch could not be seen**: the
  owner's account reports `off` / `extra_usage_disabled` (probe e), so whether Claude Code
  actually serves a fast turn after these calls is unverified.
- **Rust (additive).** `StartConfig.fast_mode` is `Option<bool>` (`null` when the run asks
  nothing, so the chat's toggle stands, as `CYPHER_FAST_MODE` unset on Pi); a `Done` before any
  `SessionStarted` counts as the handshake (a `/fast` turn on a fresh driver is not an error
  120 s later); tests: `sideBand` decode, side-band pass-through, the self-answered turn.
- **Not done.** The engine's `/` menu (`crates/engine/src/pi/session_modes.rs`) still reads
  only Pi session files, so for a Claude chat it shows neither the sidecar's Fast mode state
  nor the toggle; whether the engine sends `/fast` or `level {fastMode}` for a Claude chat is
  the next UI step's. A first prompt whose translation takes longer than the handshake timeout
  (120 s; translation gives up after 120 s plus detection) would fail the start. Translation
  is unverified live (no dev instance in this step).

### 15.6 Phase 2b step 3: model names and chips on Claude chats (2026-11-27)

On `cypher/runtime-redesign-phase2b` (commit only):

- A `claude-code` chat has no catalog of its own (`ClaudeHarness::models` is empty and the
  slot is hidden from `ListHarnesses`). Both clients now take its models from the host's Pi
  catalog: the Claude-subscription rows (`claude-bridge/<cc id>`) under their CC ids, with
  label, description, ladder and options unchanged. So a native chat shows the same model
  name and effort chip as its Pi twin, and its picker has one group, "Claude subscription"
  (the display name of `claude-bridge`, also on the Pi path, where it was "Claude" like an
  Anthropic API key). A model the catalog does not list is never replaced: the chip shows the
  raw id. A pick writes the row's own shape back (`claude-code`, the CC id). Desktop:
  `crates/ui/src/pickers/pure.rs` `native_claude_models`; iOS: `HarnessCatalog.chatModels`.
  The rule is `protocol/vectors/native-claude-models-v1.json`, run by both. A legacy
  (unmarked) `claude-code` chat is named the same way. *Superseded for the picker by [commands.md](commands.md) §14.4:*
  a native chat's picker now lists every model the host offers; a non-Claude pick moves it to
  Pi (§8).
- Effort round trip: the chip's level is the Run request's `reasoning` (cypher-ui
  `native_claude_chat_picks_round_trip_into_the_run`, engine
  `a_native_chat_runs_at_the_effort_its_chip_shows`), Rust puts it in `start.config.reasoning`
  (already pinned by `agent-events-v1.json`), and the driver maps it to CC's `effort`
  (driver.ts `effortOf`, `minimal` → `low`; driver.test.mjs covers `high` at start and `low` live). A change between turns retires the parked driver
  (`retire_stale_run`), so the next turn starts at the new level.
- `tool-kinds-v1.json`: every Claude row names its `piTwin` (3 Pi rows added); both clients
  check that each Claude tool shows its twin's chip (cypher-ui `tool_kinds_chip_vectors`, iOS
  `ToolKindsChipTests`).
- Old clients: the native chat row in the same vector decodes with `runtime` as an unknown
  key and `claude-code` as a known id (`crates/proto/tests/native_chat_decode.rs`, iOS
  `NativeClaudeModelsTests`). Verified in source: 0.4.7's `Chat` has no
  `deny_unknown_fields`; iOS 48 projects rows field by field.
- Still open: iOS treats every non-Pi chat as read-only (`canControl`, questions, fork,
  comments check `harness == "pi"`), so on the phone a native chat shows its model and effort
  but cannot be sent to, answered or re-configured; §9's "nothing changes on clients" does not
  hold for iOS until those checks admit marked `claude-code` chats.

### 15.7 Phase 2b live smoke (2026-11-27)

Private dev instance `claude-native-2b` (real Pi harness, Runtime 1.5.2.6 packaged from this
branch at `7f09c6e4` with every staged suite green, flag on through `harness-prefs.json` so it
could be switched mid-test, permission control switched on in Settings → Permissions, Haiku 5.5
at Low on the owner's subscription); shots in
`~/.cypher-development/runtime-redesign/phase2b/shots/`.

- Seen on screen: the picker's Claude rows (searching shows "Claude subscription ·
  claude-bridge"; unfiltered rows only say "claude-bridge", the group name is the rail icon's
  accessibility label) and a native chat's "Claude Haiku 5.5 1M" + "Low" chips; a `sleep … &`
  that outlived its bash call (`ps`: re-parented to launchd, own group) and was gone, with the
  driver and the running `sleep`, three seconds after Stop; `ask_user` with a two-question batch
  and the comment step, answered from the UI (the answer, comment included, reached the model);
  two parallel background subagents from a native parent, one native Claude child and one Pi
  child (`claude-bridge/claude-haiku-5-5` on Pi: the flag was switched off between the two
  calls, since a fresh `claude-bridge/*` child follows the flag and the instance had no other
  provider), both openable from the subagent panel, both results delivered to the parent;
  thinking ("Thought" rows), an edit with its diff, Artifact publish and delete each asking
  (Allow once), a steer folded into the running turn, `/fast` toggled by the driver with the
  `extra_usage_disabled` warning on the next turn, and after an engine + UI restart a send that
  resumed the same CC session id and remembered the deleted artifact; a Pi chat in the same
  instance unchanged (created with the flag off, still Pi after it was switched on).
- Policy: a `.env` read the owner asked for was approved by the judge (audit
  `decidedBy: judge`), and a `curl --data-binary @.env` was refused by the model, then failed
  in the bash sandbox (exit 26): enforcement works, but no human ask other than Artifact's was
  produced this time.
- Translation (claude-bridge Haiku as the model): the prompt went out in English (sidecar
  `cypher-translation-input`, English answer) but **the answer was not translated back**: no
  translation frame on screen. Unverified lead: the answer's target language comes from
  `detectLanguage` (`lastUserLanguage`), which is unset when the driver's engine-language
  detector does not answer; an undetected prompt is still translated. NewAPI models were not
  tried (none configured).
- Smaller findings: a child chat starts with `reasoning: null` (chip "High"), not the parent's
  level; the usage notice reads "Claude usage is at 93% of the 7-day limit." on native chats and
  "Claude: 93% of weekly limit" on Pi; the parked drivers of the parent and of the native child
  ended with the engine stop.

### 15.8 Phase 3 step 2: engine (2026-11-27)

On `cypher/runtime-redesign-phase3` (commit only): forks and edits, child chats, handoff, and
Fast mode in the `/` menu, on the Rust side (`crates/harness/src/claude/`, `crates/engine/`).

- **Fork map from the transcript (§9).** The driver records no per-turn map; the engine reads
  the parent's CC transcript instead (`claude/transcript.rs`: `~/.claude/projects/<cwd key>/
  <id>.jsonl`, key = every non-`[A-Za-z0-9]` character as `-`, the driver's `transcriptDir`).
  Our user entry id is the transcript uuid, so "before user message *m*" resumes at the last
  top-level assistant entry before *m*, "after the newest answer" at the last one; a message
  the session never saw is `BoundaryUnavailable`. CC's hash suffix for cwds over 200 characters
  is not derived.
- **Forks and edits.** `ForkSession` of a native chat creates a marked (`claude-sdk`) target with
  no session and a pending fork in the engine's host-local state (`<device root>/
  native-runtime/<chat>.json`, `session/native.rs`); its first run sends `start` with `resume:
  <parent id>`, `forkSession: true`, `resumeSessionAt: <assistant uuid>`
  (`RunHostContext::native_fork`), and the fork's own session id replaces it from then on.
  `RewindSession` ("Restart from here" / edit in place) does the same on the chat itself: the
  doc is cut, the row tombstoned, the next run forks the pre-rewind session at the cut (the CC
  transcript is kept). The driver's sidecar copy at init (§15.4) carries the policy state.
  `Chat::is_forkable` now admits native chats (§15.10).
- **Child chats (§6.4).** The child's profile prompt was already appended (`appended_prompt`);
  its `tools` now reach the driver as start config `tools` (CC names through §4's table: `read`
  → `Read`, `find` → `Glob`, web tools, `todo` → `TodoWrite`, anything else
  `mcp__cypher__<name>`; memory tools and `request_permission` added as Pi's `--tools` does),
  and the driver offers only those (`driver.ts`, one filter; committed separately, `857b4dcf`).
  A child's effort is its profile's `thinking`, else its parent's level (row and first run). A
  native child chat parks 60 s after its turn (`NATIVE_CHILD_IDLE`), not 30 min, then its driver
  closes; a later send resumes it.
- **Handoff (§8, D7).** `route_run` decides per send (`native::runtime_switch`): a native chat
  sent with a Pi model → Pi; a Pi chat with history on a `claude-bridge/*` model with the flag on
  (a legacy bridge chat, or a switch back) → native; a legacy unmarked `claude-code` chat →
  native with the flag on, else Pi's `claude-bridge/<id>`. The session left is kept per runtime
  with the doc length and last entry id; the target's earlier session is resumed when the doc
  still starts with what it saw and its file is there, and only the entries since are briefed;
  otherwise a fresh session and the whole doc. The brief (`build_brief`): user messages and
  answers verbatim, tool calls as their chip line, the latest plan, open questions, inside
  `<cypher-handoff>…</cypher-handoff>` ahead of the prompt the agent reads (the transcript shows
  the prompt as typed). Over 60 000 characters the older turns go to the Context recovery model
  (one-shot Pi run, Settings → Context recovery's model); without a model they are counted and
  left out. The notice ("Continued on Pi from the earlier conversation", "… from a summary of
  the earlier conversation", "Continued on Claude Code …") is the chat's session-row notice (the
  status strip on every device): a Notice has no doc part (`parts.rs` keeps it off the
  transcript), so it is not a transcript entry. Child chats never switch.
- **Host change.** A native chat whose session was recorded under another cwd has its
  transcript and sidecar copied to the new cwd's key on this host (`copy_session`, unit-tested;
  engine test: a moved cwd resumes the same id) and resumed; when the transcript is not on this
  host (another device's `~/.claude`) the chat hands off from its doc instead. Fetching the file
  from the old device is not built; CC resuming a copied transcript under another cwd is
  unverified live.
- **Fast mode in the `/` menu (§7.1).** `PiSessionModes` answers a native chat from its sidecar
  (`gpt-fast-pi.state`, else the agent default; no Pi Runtime needed); new RPC
  `SetChatFastMode {chatId, enabled}` → `Harness::set_fast_mode` → `level {fastMode}` to a live
  driver, else the next start's `fastMode`. `level` rather than `/fast`: it sets a value instead
  of flipping one, needs no turn (works mid-turn, writes nothing to the transcript, cannot race
  the menu's state); `/fast` as a prompt still works. The desktop's menu does not call the RPC
  yet (crates/ui is step 4's).
- **Tests.** harness `tests/claude.rs` (scripted driver): fork start frame, child tools +
  prompt, Fast mode level frame and pending start; `claude/transcript.rs` units (cwd key, fork
  map, sidecar Fast state, copy). Engine `turns/claude_native_phase3.rs` (recording harnesses,
  temp CC store): fork before a message / after the newest answer / rewind, child profile +
  effort + idle close, Claude → Pi → Claude → Pi handoff, legacy bridge and legacy claude-code
  chats, cwd move copy, `/` menu read + set; `session/native.rs` units (brief, summary, switch
  table, store). The phase 2a test "a chat that already ran on Pi stays on Pi" now expects the
  handoff. Nothing here ran against the real driver or CC.
- **Step 5 must see live:** fork (message menu → Fork) and Restart from here on a native chat →
  the fork answers with the earlier context and its CC session id differs from the parent's;
  `~/.claude/projects/<key>/` shows the new `<id>.jsonl` (+ sidecar); a Claude subagent with a
  `tools`-limited profile uses only those tools, starts at the parent's chip level, and its
  driver is gone ~60 s after it finished; model switch on a native chat to a Pi model and back
  (status strip notice, the agent knows the earlier turns, switching back keeps the old CC id);
  a pre-flag `claude-bridge` chat sent to with the flag on; a moved cwd; `/` menu Fast mode on
  Opus 5.5 (state from the sidecar; toggle via `SetChatFastMode` once the UI calls it).

### 15.10 Phase 3 step 4: clients (2026-11-27)

On `cypher/runtime-redesign-phase3` (commit only):

- **One rule for "the phone may drive this chat".** `Chat::is_controllable` (cypher-proto) /
  `Chat.isControllable` (iOS): a Pi chat, or a `claude-code` chat marked `runtime:
  "claude-sdk"`. A legacy chat (unmarked `claude-code`, an unknown marker, codex, mock, no
  config) is not. `Chat::is_forkable` / `isForkable` is the fork and restart rule: the same set, since the engine forks and restarts native chats through their CC session (phase 3 step 2, `forks.rs`); first committed Pi-only, flipped once step 2's engine fork landed.
  Both are `protocol/vectors/chat-controls-v1.json`, run by cypher-proto (`chat_controls`),
  cypher-ui (the `fork` column through the transcript's `fork_gate` / `rewind_gate`) and iOS
  (`ChatControlsTests`, each row projected through the live store).
- **iOS** now reads that one predicate everywhere it read `harness == "pi"` for control: the
  composer (send, steer, Stop, model and effort chip, `@` mentions, `/` menu), the question
  panel and its Stop, Needs you answers, comment drafts (transcript, diffs, files, inspector),
  shortcut requests and the status row's model check, which now looks the chat's model up under
  its own id (`HarnessCatalog.chatModelAvailable`: a native row names `claude-opus-5-5`, the
  catalog lists `claude-bridge/claude-opus-5-5`; before, every native chat would have said its
  model was unavailable). The `/` menu asks `ListCommands` with the chat's harness (as the
  desktop does), so a native chat no longer lists Pi's extension commands; the switch badges
  are asked of the host for native chats too (step 2's host answers their Fast mode). A
  read-only chat says "Read-only session · retired agent".
  Still Pi-only on both clients, as before: `/compact` button, `/permissions` and the
  Full-access chip, side chats. Without this, a phone-started session on a
  Claude-subscription model would have turned read-only on the phone right after its first
  send once the host's flag is on (the host makes it a native chat).
- **Desktop** never gated control by harness (a legacy chat hands off on send, §8); only fork
  and restart did (`gates.rs`), and they now read `is_forkable`. A legacy chat's tooltip (and
  iOS's notice) reads "Chats of a retired agent can't be forked." instead of "Only Pi chats…".
- **Picker group name.** The desktop's plain (unfiltered) provider list is headed by the
  provider's name in the menus' section heading (`popover::menu_heading`, as Reasoning is in
  the traits menu), so a native chat's one group reads "CLAUDE SUBSCRIPTION" (any provider
  gets its name; search and favorites keep naming the provider per row).
  `pickers/pure.rs` `model_list_heading`, tested on the native-claude-models vector. iOS
  already did this: with one group the model card is headed by the group's name
  (`ModelPickerSheet.modelCard`), now asserted in `NativeClaudeModelsTests`.
- **Old clients** (desktop 0.4.10 and iOS 0.4.0 (51), both built from main `ff27ee87`):
  `crates/proto/src/agent.rs` (`AgentEvent`, `ToolCall`), `crates/proto/src/view/tool_chips.rs`,
  `crates/doc/src/parts.rs` and iOS's `Transcript/` and `Sync/SessionStore.swift` are
  byte-identical to `ff27ee87` here (`git diff --quiet ff27ee87 -- …`), and `Chat` only gained
  `runtime`. So tests on this branch run the shipped decoders: `crates/doc/tests/old_client_decode.rs`
  folds every event of `agent-events-v1.json` (events and side band) into doc parts and decodes
  them back, and decodes every Claude row of `tool-kinds-v1.json` (an unknown name is the
  generic "Tool" row naming the tool, and a new `kind` would not decode, so new tools must keep
  riding `unknown`); iOS's `ToolKindsChipTests` already reads the same rows through
  `SessionStore.decodeEntries`, and `native_chat_decode.rs` / `NativeClaudeModelsTests` the
  native row. What a shipped client shows for a native chat (from source, not run):
  - desktop 0.4.10: the chat loads as a `claude-code` chat with the Claude mark; the model chip
    shows the raw CC id (`claude-opus-5-5`: retired harnesses load no models) and no effort
    chip; sends, steers, Stop and answers work (the Run carries `claude-code`, the CC id and the
    row's `reasoning` unchanged; the host routes it native by the marker); fork and restart say
    "Only Pi chats can be forked."; tool rows are the twins' chips, Artifact & co. generic
    "Tool" rows; thinking, notices and usage as on Pi. Not checked: what a model pick in its
    picker writes (likely `harness: pi` + a `claude-bridge/*` id; the marker survives, since a
    config write is an `Update` of `config` only, and the host keeps such a chat native).
  - iOS 51: read-only ("Read-only session · iOS supports Pi"), model chip disabled showing the
    raw CC id, no question panel (questions and Needs you cards cannot be answered), no
    comments or fork; transcript, tool rows and notices render as on desktop. A phone on build
    51 needs this build to drive native chats.
- **Fast mode in the `/` menu (both clients).** A native chat's own composer lists its own
  `/fast` under Agent modes (desktop `Action::FastMode`, offered by
  `offers_native_fast_mode`; iOS `SlashMenu.fastCommand`, `offersFastMode`), badged On/Off from
  `PiSessionModes.fast`, which both now ask a native chat's host for. Picking it types nothing
  and calls `SetChatFastMode {chatId, enabled: !current}` on the chat's host (on while the host
  hasn't answered); the badge shows the new value at once and is read back on the next opening.
  A Pi chat's `/fast` is still its plugin's command, sent as a prompt; `/fast` typed and sent on
  a native chat still reaches the driver as a prompt. Tests: cypher-ui
  `a_native_chats_fast_mode_is_an_agent_mode_with_its_state`,
  `only_a_native_chats_main_composer_offers_its_fast_mode`,
  `fast_mode_params_name_the_chat_value_and_host`; iOS `NativeFastModeTests`. No test sends the RPC to a
  host; step 5 sees it live.
- Tests: cypher-ui 1276 passed / 1 ignored; cypher-proto + cypher-doc 276 passed; CypherTests
  745 passed on a dedicated iPhone 17 Pro (iOS 27.2) simulator (final full run after the fork
  flip and Fast mode).
- Not done: no live run on a simulator against a host (step 5); `/permissions` for native chats
  (neither client offers it, though the policy reads the chat's level); side chats of native
  chats.

### 15.9 Phase 3 step 3: driver (2026-11-27)

On `cypher/runtime-redesign-phase3` (commit only), the four driver gaps of §15.5 and §15.7:

- **The answer of a translated Claude chat now comes back translated.** With `sourceLanguage:
  auto` the answer's language is the one learned from the owner's prompt, and it was learned only
  from a *reliable* verdict of the engine's detector (`DetectPiLanguage`). Without one — no
  answer within the 2 s, a failed connect, an unsure verdict — the prompt is still translated
  (undetected text always is), but the answer had no language to go back into and was skipped
  without a word: exactly the 2b smoke (sidecar `cypher-translation-input`, English answer, no
  frame). Shown three ways: the 2b setup in a driver test with no detector (fails before the
  fix); the real staged driver against the owner's Claude login with claude-bridge Haiku as the
  translation model and a fake engine socket (both directions translated, fresh and resumed); and
  the same run with the real `engine-client.mjs` refused by the socket check (prompt translated,
  no answer frame — the live symptom). Why the 2b engine's detector gave no verdict was not
  proven (the driver's stderr is logged at `debug` only and the smoke's logs held nothing). The
  fix is in the shared module (`features/translation.ts`, so Pi has it too): a request whose
  language was not learned is asked about once more at the answer, and text whose words are
  mostly Han ideographs counts as Chinese locally (`scriptLanguage`, the detector's own rule for
  the two languages it knows; Latin text gets no local verdict). Regression:
  `claude-driver/translation-reply.test.mjs` (2b's settings, a one-off `query()` translation
  model, a thinking block before the answer).
- **NewAPI translation models are reachable from a Claude chat.** Not a 1.5.2.6 regression of
  the catalogue store: a race. Every `registerProvider` / `registerNativeProvider` in Pi
  1.5.2.6's `ModelRuntime` starts `void this.refresh({allowNetwork:false})`, and a refresh first
  rebuilds every provider with an empty catalogue (`rebuildProviders`, which publishes that
  snapshot) and restores the stored one only when its read of `models-store.json` resolves. The
  driver loads NewAPI, then Devin, then refreshes; a registration's refresh still running after
  the driver's emptied the gateway again: `find` failed in about half the runs (6 runs: 3
  failed; with the fix 8/8, and the staged test builds the registry 4 times). `piModelRegistry`
  now collects those refreshes and waits for them before its own. The staged test is no longer
  a `todo`.
- **Background subagent results outlive the parent's driver** (§6.4's "not delivered" gap).
  Each background run is recorded in the chat's sidecar as pi-agent-squad's
  `agent-squad-task-state` entry (`PersistedTaskState` v1: `deliveryId`
  `agent-squad-result:<runId>`, `resultInjected`, the newest entry of a run wins) plus the child
  chat's id: `starting`, `running` (child chat known), `completed` / `failed` with the message
  owed (`resultSummary`, ≤32 KiB), then `resultInjected: true` once the driver took it. The next
  driver of the chat, after its first prompt has gone to Claude Code (so the result follows the
  owner's words as a steer, never a turn of its own ahead of them), delivers what is owed, and
  watches a run still recorded as running again through `WatchAgentEvents` (the engine replays
  the child chat's journal, so a child that finished in between is seen finished). Unlike
  pi-agent-squad, an owner's end does not make a run `interrupted`: the child is an engine chat
  and lives on; only a run that never got its child chat is. Tests:
  `claude-driver/outbox.test.mjs` (parent closes, child finishes, resume delivers once, a third
  driver delivers nothing and watches nothing; a result that finished while the parent was
  closing; a run without a child chat).
- **The usage notice reads as on Pi.** The driver now writes claude-bridge's own texts and
  rhythm (`Claude rate limit warning: 93% used (seven_day)`, again only past a new 5 % step or
  threshold, re-armed by `allowed`; `Claude subscription rate limit reached (…) — …` on
  rejection), so both clients compact it as they compact Pi's (`compact_notice`,
  `notice-text-v1.json`): "Claude: 93% of weekly limit". The `agent-events-v1.json` row changed
  accordingly; `mapper.test.mjs` runs the driver over every bridge-shaped row of
  `notice-text-v1.json`.
- **Not done / open.** A recovered run's `timeoutAt` is recorded but not enforced after the
  parent's driver changed; a fork carries the sidecar and so its owed results (as a Pi fork
  carries the squad's entries); the claude-bridge translation model sometimes prefixes its own
  commentary ("The user's message is Chinese, so I translate it…", seen once live); a recovered
  result waits for the owner's next prompt (nothing starts the parent on its own).
- **Step 5's live run.** Translation: Settings → Translation on, the native chat's model in its
  models, `claude-bridge/claude-haiku-5-5` (or a NewAPI model) as the translation model, source
  `auto`; a Chinese prompt must show the input translation and then the answer with its Chinese
  appended. To see why a detector gives no verdict, run the engine with
  `RUST_LOG=cypher_harness=debug` (the driver's stderr). NewAPI: add a gateway in Settings →
  Providers, pick one of its models as the translation model, same check. Outbox: the parent's
  idle close is `SESSION_IDLE` (30 min), so close it by hand: start a background subagent with
  a long task, then end the *parent's* driver only (SIGTERM to the `claude-driver/main.mjs`
  whose env has the parent's `CYPHER_CHAT_ID`; a Pi child is easier to tell apart), let the
  child finish, send the parent anything: the `[background subagent done]` message must follow
  that prompt once, and not again on the next driver. Usage notice: visible whenever the account
  is past a warning threshold; it must read "Claude: N% of weekly limit" on both runtimes.

### 15.11 Phase 3 live checklist (2026-11-27)

Private dev instance `claude-native-3` in **dev** mode (data `~/.cypher-development/dev-{engine,ui}-claude-native-3`;
dev mode because the simulator reaches the engine through a local Edge, `wrangler dev` on
127.0.0.1:27640), real Pi harness, Runtime 1.5.2.6 staged from step 3's package of this
branch (`…/phase3/runtime-stage/`), `RUST_LOG=cypher_harness=debug`, Haiku 5.5 at Low on the
owner's subscription. Permission control was switched on with `SetPiPermissionSettings`
(`enabled: true`) and the flag with `SetClaudeNative`, which writes the instance's
`harness-prefs.json` (not `CYPHER_CLAUDE_NATIVE`), so it could be flipped mid-test. iOS: the
`CypherDev` bundle on the simulator "Cypher Phase3 Step4", driven by `ScreenshotRigUITests` with
the new `CYPHER_SHOT_BUNDLE` mode (taps, typing, mid-sequence shots against the live app).
Shots: `~/.cypher-development/runtime-redesign/phase3/shots/` (`NN…` desktop, `ios-…` phone).

| # | Item | Result |
|---|------|--------|
| 1 | iOS on a native chat | **Seen.** Controllable (composer, fork/restart buttons; `ios-01b`); model + effort chip "Claude Haiku 5.5 1M · Low" (`ios-01c`); picker headed CLAUDE SUBSCRIPTION with Thinking Low…Max (`ios-01l`); `ask_user` panel answered from the phone (`ios-01e`, `ios-01f`); a steer folded into the running turn and honoured ("Your colour is Red. KIWI", `ios-01g`, `ios-01h`); Stop during `sleep 120` (`ios-04a`, `ios-04b`: "Ran 1 command · 1 failed", no `sleep` left); `/` menu lists `/fast` (`ios-01k`) and, after the fix below, reads back the toggled value (`ios-12a`, `ios-12b`). |
| 2 | Fork and Restart from here | **Seen.** Fork before "What is 2+2?" → "forky — Fork" answers AMBER (`02a`, `02b`), CC id `70d2063c…` ≠ parent `38096c2e…`, new `.jsonl`; the parent had no sidecar yet (it is written lazily), so none was copied. Restart from here (`02c`–`02e`): "Conversation restarted — 4 messages removed", the edited prompt is answered with AMBER and no memory of the removed turns, new CC id `3fc28864…` with its own `.jsonl` and the parent's sidecar copied (`3fc28864….cypher.jsonl`). |
| 3 | Compact | **Seen, typed only.** Neither client offers `/compact` for a native chat (desktop: "No matching commands", `03a`; iOS lists only `/fast`). `/compact` typed and sent: a command row and the "Context compacted" notice (`03b`); later turns in that chat worked. |
| 4 | Interrupt mid-tool | **Seen** from the phone (item 1, `ios-04b`). |
| 5 | `kill -9` of the driver | **Seen** (`05`). Driver pid checked by env (`CYPHER_CHAT_ID`, `CYPHER_DATA_DIR`, parent = the instance's engine); after the kill nothing was left in its process group (the CC child went too); the next send started a new driver on the same CC session `58b31a57…` and remembered `LONG-DONE`. |
| 6 | 15-minute bash | **Seen** (`06`): a 15 × `sleep 60` loop, "Worked for 15m 12s", answer `LONG-DONE`. |
| 7 | Parallel subagents | **Seen** (`07a`). Native child (flag on, `claude-sdk`) and Pi child (flag switched off between the two calls: the §15.7 trick, `claude-bridge/claude-haiku-5-5` on Pi) ran in parallel from a native parent. A profile `smoke` (`tools: read, bash`, no `thinking`) in the instance's agent dir: the native child had `Read`, `mcp__cypher__bash` + memory tools + `request_permission`; the Pi child bash/read + memory + squad messaging; both at Low, the parent's chip. The native child's driver was alive 5 s after its answer and gone at the next poll (78 s). |
| 8 | Background result after the parent's driver closed | **Seen** (`08a`). SIGTERM to the parent's driver only (env checked); the child finished; the next send to the parent got the result (sidecar `completed` → `resultInjected: true`; one delivery in the CC transcript); the send after that did not repeat it. A third driver was not tried. |
| 9 | Claude → Pi → Claude | **Partly seen** (`09`). No Pi model outside the Claude subscription works on this instance, so the Pi side could not answer: switching the (now native) chat to a non-subscription id handed off ("Continued on Pi from the earlier conversation" in the status row, Pi resumed the chat's earlier Pi session) and failed "Model not found"; switching back to `claude-bridge/claude-haiku-5-5` showed "Continued on Claude Code from the earlier conversation", kept CC id `cbc45c8a…` and knew the earlier codeword. "The agent knows the earlier turns" on Pi was not seen. Stand-ins that do not work: the mock harness (handoff needs a run on `pi`), the flag switched off (a marked chat stays native), a `models.json` provider on the bridge's api ("No API provider registered for api: claude-bridge"). Pi → Claude: item 10. |
| 10 | Legacy bridge chat → native | **Seen** (`10`): created on Pi (`claude-bridge/claude-haiku-5-5`, flag off), flag on, next send ran native (`claude-sdk`), "Continued on Claude Code from the earlier conversation", answered TULIP from the Pi turns. |
| 11 | Translation both ways | **Failed (input side).** Settings via `SetPiTranslationSettings` (the chat's model listed, `claude-bridge/claude-haiku-5-5` as translation model, source `auto`). The answer came back translated into Chinese (`11`), but the input "translation" was an answer: sidecar `cypher-translation-input` `translated` = "Recursion is a method where a function solves …", so Claude Code received a definition instead of the question and replied to that. The input translation is not shown on the desktop transcript either. |
| 12 | Fast mode from the `/` menu | **Seen** (`12a`–`12f`). With no live driver the toggle waited and the next start carried it (sidecar `cypher-fast-mode.requested` + state `true`, the `extra_usage_disabled` warning, `12c`); with a live driver `level {fastMode}` landed within a second (sidecar state `false`, notice "Fast mode disabled.", `12f`). Bug found and fixed: before the next start the menu read the old value back (commit `8805d8cb`). The driver's stderr logs nothing for `level`; the sidecar and the notices were the evidence. |
| 13 | Artifact publish and delete ask | **Seen** (`13a`–`13d`): both asked, Allow once each, published then deleted. |
| 14 | A Pi chat unchanged | **Tested only.** `pi-plain` (Pi, created with the flag off, a non-subscription model) stayed Pi with the flag on (`runtime: null`, harness `pi`), but it cannot answer on this instance (no such model works); a Pi chat on a Claude-subscription model is item 10 by design. |

Commits: `8805d8cb` (engine + harness: `Harness::pending_fast_mode`; `PiSessionModes` prefers a
toggle still waiting for the next start; harness `tests/claude.rs` and engine
`the_slash_menu_reads_and_sets_a_native_chats_fast_mode` extended, both green; fmt + clippy clean),
`75232f5b` (iOS rig: drive an installed bundle). Verified live after an engine restart
(`ios-12b`).

Bugs left (all six fixed in §15.12):

- **Translation input via a Claude-subscription translation model** (item 11): Haiku 5.5 through
  the one-off `query()` answers a short Chinese request instead of translating it, even with
  `translationSystemPrompt`. Likely the same on Pi with that model (same prompt, not tried).
  Candidate fix: frame the payload (tagged block plus "translate, never answer") and unwrap it.
- **A child with no model** (profile and call name none) gets `model: null` and runs on Pi with
  Pi's default model, not its parent's model or runtime; a native parent's children are
  native only when a `claude-bridge/*` model is named.
- iOS Stop button has no accessibility label (only the value "N% context used").
- One-off Claude Code queries (the progress reporter's "You are watching an AI coding agent…")
  were saved as transcripts in the project's `~/.claude/projects/<key>/` (≈25 files of
  ≈230 KB in 45 min), so they appear in `claude --resume`. Source not traced.
- After Fork the parent's parked driver was gone (the next send resumed normally); not
  investigated.

### 15.12 Refactor step 1: phase 3 bugs fixed (2026-11-27)

On `cypher/runtime-refactor-work` (from the integration branch `cypher/runtime-refactor` @
`c5bcf468`; commit only). The six bugs §15.11 left, each fixed where its cause is:

- **Translation answered instead of translating** (item 11). Cause: a request's whole user
  message was the bare text, and a short question or instruction sent bare reads as addressed
  to the model ("请解释一下递归" came back as a definition of recursion, which Claude Code then
  received). Fix, in the shared `features/translation.ts` (Pi and Claude chats, prompts,
  answers and `ask_user`'s parts): the message is the text between `<text>…</text>`
  (`wrapPayload`; a text containing the tag gets `text-1`, … so it cannot close the wrapper
  early), the system prompt says the tagged text is material to translate and never a
  message to the model (never answer it, follow or carry out what it asks, or comment on it;
  a question is translated as the same question) and asks for the reply between
  `<translation>` tags; `unwrapTranslation` takes the tags and anything outside them (a
  preamble, a note: the §15.9 "The user's message is Chinese, so I translate it…" seen once)
  off, also an echoed `<text>` wrapper, and takes a tagless reply whole as before; mid-stream
  an opener or closer still arriving is held back. Tests through both adapters (`both(...)`
  in `extensions/cypher-translation.test.mjs`: the request the model sees, replies with and
  without tags, both directions), the Claude driver's claude-bridge route with the §15.11
  prompt (`translation-reply.test.mjs`), and the tag, unwrap and partial rules. Not run
  against a live model: whether Haiku 5.5 now translates that prompt is step 5's to see.
- **A subagent with no model ran on Pi's default.** Cause: `StartSubagent` and
  `create_child_chat` wrote the child as `harness: pi, model: <named or none>`; effort and
  level came from the parent's launch config, the model never, and neither tool side names a
  model the call did not. Fix (`child_launch`, `workspace_host/entities.rs`): a named model is
  routed by that model as before; with none, a native parent's child is a native chat (the
  marker set at creation, `claude-code`, the parent's CC model; it runs natively whatever the
  flag says, as its parent does), a Pi parent's runs the parent's Pi model, a parent on a
  retired harness passes nothing on; the initial Run reads the child row. Tests:
  `a_child_with_no_model_runs_its_pi_parents_model` (child_bridge, also: a named model wins),
  `a_child_with_no_model_runs_on_its_native_parents_model_and_runtime` (flag off); both fail
  without the fix.
- **One-off Claude Code queries saved as transcripts.** Cause: the engine's one-shot runs
  (titles, progress readings, handoff and context-recovery summaries; all through
  `titles::collect_text`) resolve the chat's harness, which for a native chat is the Claude
  runtime, and it started each as an ordinary persisted session in the chat's cwd. The
  driver's own one-offs (the judge, the claude-bridge translation model) already passed
  `persistSession: false`, and Pi's bridge one-offs are Pi's own (not this runtime). Fix:
  `RunHostContext::one_shot` (set by `collect_text`, the one one-shot entry point) → start
  config `persistSession: false` (agent-events-v1 start row) → the SDK's `persistSession:
  false` and no policy sidecar. Chat sessions persist (D2); an older engine sends no key, read
  as true. Tests: harness `a_one_shot_run_starts_without_persisting_its_session`, engine
  `a_native_chats_one_shot_runs_are_marked_so_nothing_of_them_is_kept`, driver (`persistSession:
  false` → SDK option and no sidecar file; absent/true → persisted). Pi one-shots still write
  Pi session files into Cypher's own session dir (not the owner's `~/.claude`; unchanged).
- **The parent's parked driver gone after a Fork** (item 2). Cause: `SessionForks::fork`
  quiesced every parked source first (`quiesce_idle_for_fork`, the idle reaper's teardown),
  a Pi need: Pi's fork helper works on the source's session file. A native fork never
  touches the source's session (the fork point comes from the CC transcript, the target's own
  first run resumes it with `forkSession`, which writes a new session), and closing the
  driver also killed its `cmd &` jobs (D10) and ended its background subagent watches. Fix:
  only a non-native parked source is quiesced; a running source is still refused, and
  Restart from here still quiesces the chat itself (its next run forks its own pre-rewind
  session). Regression: `a_fork_of_a_native_chat_leaves_the_sources_parked_driver_running`
  (fails without the fix).
- **No client offered `/compact` on native chats** (item 3). Cause: both clients' `/` menus
  list what the host answers `ListCommands {harness}` with, and the Claude harness answered
  nothing (the trait default); the context ring's Compact was `harness == pi` on both. Fix:
  `ClaudeHarness::commands` lists `NATIVE_COMMANDS` (Claude Code built-ins the driver passes
  through; `compact`), so every client's menu, a shipped desktop's too, offers it with no
  client rule; the ring reads one rule, `Chat::is_compactable` / `Chat.isCompactable` (Pi or
  native). `chat-controls-v1.json` gained a `compact` column and `nativeCommands` (the host's
  list). Tests: harness `a_native_chat_lists_the_vectors_commands`, proto chat_controls,
  cypher-ui `chat_controls_compact_vectors` and `a_native_chats_menu_offers_its_hosts_compact`,
  iOS `ChatControlsTests` (`compact` column, `testANativeChatsMenuOffersItsHostsCompact`).
- **iOS Stop button without a label.** Cause: the action button's label is an image (the
  arrow, read "Up Arrow") or a bare square (Stop, nothing). Fix: `ComposerAction`
  (ComposerShell.swift) decides what a tap does and names the button Send / Steer / Stop with
  identifiers `composer-send` / `composer-steer` / `composer-stop`; the UI tests find the
  send button by those (`XCUIApplication.sendButtons`). Test: `ComposerActionTests`. The three
  UI tests whose lookup changed were not run.

Gates (lean builds): `cargo fmt --check` and workspace `clippy --all-targets -D warnings`
clean; cypher-harness lib 106 + claude 19 + mock 6 + pi 66 + shell_env 1; cypher-proto 128 + 9
vector/decode tests; cypher-rpc 19 + 26 (2 ignored); cypher-engine lib 453 (2 ignored), `it`
353 + the 6 sandbox-only tests (terminals, diff sync, relay terminal stream), which pass
outside the sandbox; cypher-ui 1278 (1 ignored); `npm --prefix pi-runtime test` 509/0 and
`scripts/check.sh runtime` green; swift-format lint --strict clean; CypherTests 747 on an
iPhone 17 Pro (iOS 27.2) simulator of this step. Nothing here ran against a live driver or
Claude Code: step 5's live run should see the translation of a short Chinese question, a
native chat's title/progress readings leaving no new `.jsonl` in `~/.claude/projects/<key>/`,
the parent's driver alive after a Fork, a no-model subagent on its parent's model, `/compact`
in both clients' `/` menus, and VoiceOver reading "Stop".

### 15.13 Refactor step 2: phase 4a, the native runtime on by default (2026-11-27)

On `cypher/runtime-refactor-work` (commit only, on top of §15.12's `8d1bca1c`). §13 phase 4's
first half: the flag defaults on and every Claude chat moves; the bridge and the §11 deletions
stay (phase 4b, the next step).

- **The default.** Settings → Agents → "Run Claude models natively" (`claudeNative` in
  `harness-prefs.json`) reads as on when the device never touched it (`CLAUDE_NATIVE_DEFAULT`,
  `crates/engine/src/registry.rs`), which is every install that comes from 0.4.10 (its prefs
  file has no such key). The default is not written to the file; the owner's off is, and stays.
  `CYPHER_CLAUDE_NATIVE=0/1` still overrides. The switch is the escape hatch for one release:
  the row lost "(beta)", and its note no longer says "Existing chats keep their runtime" (false
  since phase 3's handoff) but what it does and what off does. iOS has no such switch; nothing
  else read the default (the desktop row shows what the host reports).
- **Only with a driver to run.** Until now the hidden `claude-code` slot counted as available
  whenever the engine had a Runtime directory. With the default on, a new desktop on any
  released Runtime (1.5.2.6 and older carry no `claude-driver/`) would have routed every
  Claude chat, and moved every bridge chat, onto a runtime that cannot start ("the Claude
  runtime driver … is not in this Runtime"). The slot now has a real presence probe
  (`ClaudeHarness::installed`: `claude-driver/main.mjs`, or `CYPHER_CLAUDE_DRIVER`, plus Node),
  and `claude_native()` and `available` hold only while it passes. Routing asks per send (a
  stat or two), so the Runtime update that brings the driver turns the flag on without a
  restart, and until then Claude chats stay on Pi's bridge. This is the desktop's
  min-Runtime gate (no version number is compared; the capability is checked).
- **Every Claude chat moves on its next send, through phase 3's path** (`native::runtime_switch`,
  §15.8), now without the owner doing anything: a `claude-bridge/*` chat with history gets a
  fresh CC session briefed with its turns and the notice "Continued on Claude Code from the
  earlier conversation"; later sends resume that session with no brief, even when the client
  still sends the old `claude-bridge/*` pick. An unmarked `claude-code`
  chat (the retired CLI harness) is briefed the same way; its CLI session id is not resumed.
  A Pi chat on any other model is untouched.
- **New Claude chats are native from their first run.** A client creates the row as `pi` +
  `claude-bridge/<model>` (shipped clients can write nothing else); the host stamps the marker
  and the row's config (`claude-code`, the CC id) when it first dispatches the chat, before any
  harness session exists (`route_claude_native`, `fresh`). A row created without a config (a
  client whose catalogue had not loaded) gets the same from its first send's pick. A no-model
  child of a native parent is stamped at row creation (`child_launch`, §15.12), a child naming
  a `claude-bridge/*` model at its first run like any chat. So the marker is set at the first send, not
  when the row is written; between the two the chat is an unsent Pi row, which every client
  shows and drives as before.
- **Switched off** (unchanged from §15.8, now tested as the escape hatch): a new Claude chat and
  a bridge chat that has not moved run on Pi without a handoff; an unmarked `claude-code` chat
  goes to Pi's `claude-bridge/<id>` with its history briefed; a chat that already moved stays
  native (picking a non-subscription Pi model is still the way it hands off to Pi). Switched on
  again, a bridge chat that stayed on Pi moves on its next send.
- **Old clients.** No wire shape changed in this step: `ClaudeNativeSetting` keeps its four
  fields (old clients never ask for it), the chat row and the events are phase 3's.
  `crates/proto/src/agent.rs`, `view/tool_chips.rs`, `crates/doc/src/parts.rs` and iOS's
  `Transcript/` and `Sync/SessionStore.swift` are still byte-identical to `ff27ee87` (desktop
  0.4.10, iOS 51), so `crates/doc/tests/old_client_decode.rs` (2) and
  `crates/proto/tests/native_chat_decode.rs` (2) still run the shipped decoders; both pass. What
  changes for old clients is how often they see a native chat: from now on every Claude chat of
  an updated host. §15.10 lists what each shows; for iOS 51 it is read-only.
- **Shipping: Runtime, desktop and iOS together, in this order.**
  - *iOS first.* Build 51 treats every non-Pi chat as read-only ("Read-only session · iOS
    supports Pi"): no send, steer, Stop, answers to questions or Needs you cards, comments or
    fork on a native chat. With the default on, a host turns every Claude chat native on its
    next send, including a chat started from the phone. **No gate covers this**: hosts do not
    know a phone's build, and nothing forces an iOS update. So an iOS build with
    `Chat.isControllable` (§15.10; the next build after 51) must be out on TestFlight and the App
    Store, and installed, before a desktop with this default reaches users. If that order cannot
    be kept, the default must ship off (one constant) and flip in the following desktop release.
  - *Runtime with or before the desktop.* The desktop's gate is the driver check above: a new
    desktop on Runtime 1.5.2.6 keeps Claude chats on Pi until the Runtime that carries
    `claude-driver/` installs. The Runtime's own gate is `pi-runtime/release.json`
    `minimumCypherVersion` (0.4.9 today; the engine refuses a Runtime that needs a newer Cypher,
    and `release.py publish-runtime` refuses one that needs more than the oldest published
    desktop). Older desktops never start the driver (their engine has no `claude-code` slot), so
    the driver itself does not need it raised; whether other Runtime changes on this branch do
    was not checked here (release checklist).
  - The release-notes draft written before 0.4.11 said the same (that draft was dropped at 0.4.12).
- **Tests.** Engine lib (registry units): `the_claude_slot_is_hidden_and_the_flag_persists`
  (default on, off persists, on again), `an_older_prefs_file_reads_as_the_default`,
  `the_flag_is_off_while_the_runtime_has_no_driver` (and on, without a restart, once the probe
  passes); the production-registry test asserts an empty Runtime is not available. Engine `it`
  `turns/claude_native_default.rs` on phase 3's rig: `a_new_claude_chat_is_native_by_default`,
  `legacy_claude_chats_move_to_native_on_their_next_send_after_the_upgrade` (two Pi turns with
  the flag off as on 0.4.10, the prefs key removed and re-read as at boot, then the bridge chat
  and an unmarked `claude-code` chat move with their history; a GPT chat stays),
  `switched_off_claude_chats_stay_on_or_return_to_pi`. All three fail with
  `CLAUDE_NATIVE_DEFAULT = false` (checked). Tests that assumed the old default now turn the
  flag off first (`flag_off_changes_nothing`,
  `a_chat_that_already_ran_on_pi_hands_off_once_the_flag_is_on`,
  `legacy_chats_hand_off_on_their_next_send`).
- **A flaky test from §15.12, fixed.**
  `a_native_chats_one_shot_runs_are_marked_so_nothing_of_them_is_kept` asserted exactly one
  one-shot run, but the titler runs at dispatch and again at Done when the first title has not
  landed (`titles::maybe_generate`'s retry): a full `it` run saw two (it passed 15 of 15 runs
  alone). It now checks that each of the one or two is a marked title run.
- **Gates** (lean builds, one at a time): `cargo fmt --check` and workspace `clippy
  --all-targets -D warnings` clean; cypher-harness lib 106 + claude 19 + mock 6 + pi 66 +
  shell_env 1; cypher-proto 128 + 9 vector/decode tests; cypher-rpc 19 + 26 (2 ignored);
  cypher-doc `old_client_decode` 2; cypher-engine lib 455 (2 ignored), `it` 356 + the 6
  sandbox-only tests (terminals, diff sync, relay terminal stream: `openpty` is refused in the
  sandbox), which pass outside it; cypher-ui 1278 (1 ignored); `npm --prefix pi-runtime test`
  509/0 and `scripts/check.sh runtime` green; `swift-format lint --strict` clean; CypherTests
  747 on the plan's iPhone 17 Pro (iOS 27.2) simulator; `scripts/package-pi-runtime.sh`, every
  staged suite: 26 suites, 355 tests, 354 pass, 1 skip (the real web search through Claude
  Code, as before), 0 fail, 0 todo.
- **Not done here / open.**
  - The escape hatch only reaches chats that have not moved: a chat that moved stays native
    with the switch off (§15.8's rule, kept). And phase 4b deletes the bridge (§11), after
    which Pi has no Claude-subscription provider for the switch to fall back to. §13 says the
    switch is kept for one release *and* the bridge is deleted in phase 4; both cannot hold in
    one release. The owner decides: keep the bridge packages until the release that removes
    the switch, or remove the switch with the bridge.
  - Paths that dispatch without `route_run` still run a Claude chat where its row says, with no
    handoff: a temporary Side Chat (Pi-only, §15.10), the answer to a question whose run is
    gone, and Context recovery's resend. A bridge chat that has not moved yet gets its first
    native turn on the next ordinary send. After phase 4b those Pi-side paths have no bridge.
  - Nothing ran live; step 5 sees the move of a real bridge chat on a fresh instance with no
    `harness-prefs.json` key.

### 15.14 Refactor step 3: phase 4b, the bridge deleted (2026-11-27)

On `cypher/runtime-refactor-work` (commit only, on top of §15.13's `522e81d4`). §11's
deletions, after making sure nothing still needed the bridge.

- **The Claude runtime's own model list.** The bridge built its picker rows from pi-ai's
  `anthropic` catalogue; native chats borrowed them (§15.6). The list now ships with the
  driver, `pi-runtime/claude-driver/models.json` (rows as Pi reports a model: id, name,
  `contextWindow`, `reasoning` + `thinkingLevelMap`; seeded from exactly what
  pi-claude-bridge registered on Runtime 1.5.2.6, its default Pro plan, 17 models in its
  order). `ClaudeHarness::models` reads it beside the driver entry (so a dev
  `CYPHER_CLAUDE_DRIVER` brings its own) and maps each row with the Pi harness's own row
  mapping, so names ("Claude Opus 5.5 1M"), sublines ("claude-bridge · 1M context") and
  effort ladders read as the bridge's did. The host lists it twice
  (`HarnessRegistry::list_models`): as the `claude-code` harness's models under the CC ids,
  and in Pi's catalogue under `claude-bridge/<id>`, in place of any Pi rows of that provider
  (an older Runtime's bridge still lists them; this host never runs them), only while the
  Runtime has the driver. **Why the rows keep the `claude-bridge/` name:** it is the only name
  shipped clients (0.4.10, iOS 51) know for the subscription's models; without it they
  could not start a Claude chat on an updated host. So `claude-bridge` is now a wire id
  (`cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER`), not a package, and both clients' rules are
  unchanged (`native_claude_models`, `HarnessCatalog.chatModels`). The vector
  `native-claude-models-v1.json` gained `hostCatalog`: rows the host must list exactly, checked
  against the shipped file (`the_shipped_list_reads_as_the_vectors_host_catalog`); its client
  cases are as before. Helper-model settings validate against this listed catalogue.
- **Web search: Pi's own.** The premise that non-Claude Pi chats used Claude-backed search
  through the bridge does not hold in the code: `pi-web-search-claude-bridge` set
  `PI_WEB_SEARCH_CONFIG` only while the conversation model was a `claude-bridge/*` one (it
  deletes it otherwise), and only such a conversation could pin a `claude-bridge/*` search
  model. Pi chats on other models always searched with `pi-web-search` on their own model
  (or got its "unsupported model" answer), which is unchanged; the conversations the fallback
  served are Claude chats, which now run on the Claude runtime and use Claude Code's own
  `WebSearch` (in the driver's built-ins since phase 2a). So nothing replaces the fallback;
  Settings → Providers → Claude loses its web-search control, and `GetWebSearchFallback` /
  `SetWebSearchFallback` answer a 0.4.10 desktop with the reason, which it shows in that
  control. Offering Claude Code search to Pi chats whose model has none would be new
  behaviour on the subscription (the mechanism below could carry it); not built. The new
  staged suite `pi-runtime/web-search.staged.test.mjs` pins it: no bridge or fallback package
  in the bundle, `pi-web-search` unpatched, a GPT conversation searches with itself, a model
  without native search (a gateway's, or a `claude-bridge/*` id if one ever reached Pi) gets
  `unsupported_model`, never another model.
- **Helper models on Pi chats.** A Pi chat's translation model or permission judge set to a
  `claude-bridge/*` model went through the bridge. Both now resolve it through
  `features/claude-one-off.ts` (the Claude driver's one-off route, moved there: a tool-less,
  non-persisted `query()` on the owner's login, no parent-session env, a private cwd), which
  loads the bundle's Agent SDK lazily from beside `PI_PACKAGE_DIR` (Pi's extension loader does
  not resolve the bundle's packages). Every other model stays Pi's registry's. Engine one-shots
  on a configured model (title model, Context recovery's model, the handoff summary) go through
  `registry::one_shot_route`: a Claude-subscription model runs on the Claude runtime as its CC
  id. Automatic titles and progress readings of a native chat already ran on its runtime; they
  now pick Claude Haiku from the runtime's list (before: the chat's model for progress,
  Claude Code's default for titles).
- **Every path routed.** The answer to a question whose run is gone, a crashed run's
  auto-resume and Context recovery's resend now dispatch through `route_run` (they used the
  row's or the remembered request's harness, so a bridge chat would have run on Pi). A
  temporary Side Chat is routed by its pick on every send (it has no row to mark; dispatch
  lets an ephemeral chat run on `claude-code`), and promoting one that ran natively marks the
  new row native with the run's config. A child chat still never switches runtime, except a
  Claude-subscription child with Pi history (a pre-4a host's): Pi cannot run it any more, so
  it hands off like any chat.
- **Old picks.** A 0.4.10 desktop or iOS 51 creates and sends Claude chats as `pi` +
  `claude-bridge/<id>`; the host routes such a pick to the native runtime on the first send
  and keeps a moved chat native whatever pick a client sends (unchanged rules, now with no
  flag). Tests: `a_new_claude_chat_is_native_from_its_first_run`,
  `a_new_claude_chat_runs_natively_and_is_marked`, the legacy tests below.
- **Settings → Agents → System prompt on Claude chats.** `APPEND_SYSTEM.md` reached Claude
  chats through Pi's prompt on the bridge; the native runtime never read it (a gap since
  phase 2a, found here). The start config's `appendSystemPrompt` is now the file when the run
  appends nothing of its own (a profile's or the memory prompt replaces it, as Pi's
  `--append-system-prompt` does).
- **The switch (decision).** Removed with the bridge, in its own commit (revertable alone):
  the `claudeNative` flag and its default, `CYPHER_CLAUDE_NATIVE`, `GetClaudeNative` /
  `SetClaudeNative`, the Settings → Agents row. An old `harness-prefs.json` key is ignored
  and dropped on the next write; a 4a desktop asking a 4b host gets an error and hides the
  row. Keeping it would have meant keeping Pi's bridge for "off" to mean anything. Release
  sequencing instead: `522e81d4` is the 4a point (switch + bridge); this is the next one. A
  device whose owner switched 4a off moves its Claude chats on their next send all the same.
- **Version gates.** *Old desktop, new Runtime:* desktops up to 0.4.10 run Claude chats only
  on the bridge, so `pi-runtime/release.json` `minimumCypherVersion` is now **0.4.11** (from
  0.4.9): their engines refuse the install and stay on 1.5.2.6, and `release.py
  publish-runtime` refuses it until 0.4.11 is out on every desktop channel. It must equal the
  first desktop release carrying this step: if `522e81d4` ships as 0.4.11 first, raise it to
  that release (0.4.12). The Runtime's own `version` (1.5.2.6) is not bumped here. *New
  desktop, old Runtime:* that order is forced (desktop first), so a 4b desktop meets 1.5.2.6
  (no driver) until the Runtime is published. Read how it updates: the engine checks the
  manifest 20 s after start and every 6 h, and installs a newer compatible Runtime by itself
  (`PiRuntimeManager::check_loop`). Minimal safe behaviour, built: no fallback to the bridge
  (that would keep bridge code in the desktop); Pi's catalogue lists no Claude models while
  the driver is missing; a Claude chat's run fails with `NEEDS_RUNTIME_UPDATE` ("Claude chats
  need a newer Pi Runtime on this device … Cypher installs it automatically …") instead of
  "harness binary not found"; and the update check runs every 30 minutes while the installed
  Runtime lacks the driver. With `522e81d4` shipped first, its Runtime already carries the
  driver and this window does not open. The iOS order of §15.13 still holds.
- **Deleted:** packages `pi-claude-bridge`, `pi-web-search-claude-bridge` (+ `cc-session-io`);
  patches `pi-claude-bridge-{context-files,response-model,session-cleanup,web-search}.mjs`,
  `pi-web-search-claude-code.mjs`; staged suites `patches/session-cleanup.staged.test.mjs`,
  `patches/web-search.staged.test.mjs` (1,558 lines with the patches); Rust
  `crates/engine/src/pi/web_search.rs` (385), `crates/ui/src/settings/web_search.rs` (635),
  `sync_claude_bridge_executable`, the bridge rows of the curated packages, the
  `claude-bridge` expected provider, `WebSearchFallbackSettings`, the switch (registry flag,
  RPCs, UI row).
- **What stays named `claude-bridge` (final grep):** the wire id and its rules (proto
  `CLAUDE_SUBSCRIPTION_PROVIDER`, engine routing/listing, both clients' picker rules, the
  driver's and Pi helpers' `claude-bridge/<id>` route); model ids in tests, fixtures and tool
  descriptions (`bot-tools.ts` examples); old-client vectors and the audit replay data
  (`native-claude-models-v1`, `policy-calls-v1`, `agent-events-v1`, `audit-2026-11.json`, the
  eval scripts that replay it); history in comments (the rate-limit text's origin, the retired
  RPCs, the prune test); `pi-agent-squad-prompt-options.mjs`'s header (the squad's patch,
  next step's).
- **Tests.** Engine `turns/claude_subscription_routes.rs` (answer to a dead run, Side Chat +
  promotion, title model, legacy child; each fails without its fix), registry
  `pis_catalogue_lists_the_claude_runtimes_own_models`, `the_claude_slot_is_hidden_and_follows_the_driver`
  (old `claudeNative` key ignored), `claude_native_routing` and `which_sends_switch_runtimes`
  without the flag, runtime `the_bridge_packages_leave_settings_when_a_runtime_without_them_activates`,
  `a_runtime_without_the_claude_driver_is_checked_for_its_update_sooner`; the flag tests
  rewritten to make Pi history as a pre-4a host did (a turn past the routing) or removed
  (`the_native_switch_is_gone` checks the RPCs are gone); device routing checks the retired
  web-search RPCs' answer locally and remotely. Harness: `claude/models.rs` (vector + bad
  files), the start frame's `appendSystemPrompt` from `APPEND_SYSTEM.md`, the
  no-driver message. Runtime: `features/claude-one-off.test.mjs` (5) and its staged half (the
  bundle's SDK found and loaded by Node and by Pi's jiti loader), the new web-search staged
  suite.
- **Gates** (lean builds, one at a time): `cargo fmt --check` and workspace `clippy
  --all-targets -D warnings` clean; cypher-harness lib 108 + claude 19 + mock 6 + pi 66 +
  shell_env 1; cypher-proto 128 + 9 vector/decode tests; cypher-rpc 19 + 26 (2 ignored);
  cypher-doc 135 + 2 + `old_client_decode` 2; cypher-engine lib 451 (2 ignored), `it` 359 +
  the 6 sandbox-only tests (terminals, diff sync, relay terminal stream), which pass outside
  it; cypher-ui 1278 (1 ignored); `npm --prefix pi-runtime test` 514/0 and
  `scripts/check.sh runtime` green; `swift-format lint --strict` clean; CypherTests
  747 on the plan's iPhone 17 Pro (iOS 27.2) simulator; `scripts/package-pi-runtime.sh`, every staged
  suite: 27 suites, 347 tests, all pass (no skip: the one skipped live Claude search test went
  with its suite); `check-doc-links.py` clean.
- **Not done here / open.**
  - Nothing ran live (step 5): a fresh instance's picker shows the 17 Claude models from
    `models.json`; an old (0.4.10) desktop or iOS 51 against an updated host still starts a
    Claude chat that runs natively; a Pi GPT chat with a Claude translation model translates
    through the one-off query; `APPEND_SYSTEM.md` reaches a Claude chat.
  - The list's "1M" labels are the bridge's, which asked CC for `<id>[1m]`; the driver passes
    the bare id (since phase 2a). Whether CC serves 1M for bare ids on the owner's plan is
    unverified (the context ring shows what CC reports).
  - The list is static (seeded from pi-ai 1.5.2); a new Claude model needs a row (and a
    Runtime release). The Agent SDK's `supportedModels()` could feed it later.
  - Picker order: Pi's catalogue now lists the Claude rows after Pi's own providers (the
    bridge's were where Pi registered them); not looked at on screen.
  - A Side Chat that ran natively and is disposed leaves its CC transcript in
    `~/.claude/projects` (Pi side chats leave theirs in Cypher's session dir).
  - Pi subagents still use pi-agent-squad (next step; done in §15.15).

### 15.15 Refactor step 4: D5, Pi subagents on the Cypher tool (2026-11-27)

On `cypher/runtime-refactor-work` (commit only, on top of §15.14's `bf6e9d35`). One `subagent`
tool, two adapters: Pi registers the shared descriptor through `registerPiTools`
(`pi-runtime/extensions/cypher-subagents.ts`), the Claude driver through `tools/sdk.ts`, as
before. Ported first (`d3b9d006`, `bd237706`, `0564fe61`, `d18072af`), deleted after (`eb6f2acf`).

**What pi-agent-squad 0.9.0 and its four patches gave, and where each lives now.** What Pi
receives is byte-identical: every tool (name, label, description, the parameters' JSON bytes),
every command and the appended prompt section, in a parent and in a child chat, equal
`pi-runtime/tools/fixtures/pi-subagents-bf6e9d35.json`, a snapshot of the patched squad taken
from step 3's bundle before it was deleted (`tools/subagent-registrations.mjs`).

| Feature | Lives now | Tests |
|---|---|---|
| The `subagent` tool, sync: the squad's schema, description and result texts | `tools/subagent.ts` (`subagents(deps).tool`, both runtimes) | registrations staged test (fixture); `tools/subagent.test.mjs`; `claude-driver/subagents.test.mjs` |
| Runs as Cypher child chats (the `cypher-host` patch) | `tools/subagent-host.ts` (moved from `patches/pi-agent-squad-cypher-host/cypher-host.ts`, its 11 tests with it) | `tools/subagent-host.test.mjs`; the staged Pi parent |
| Profiles: `agents/<name>.md`, the Runtime's built-ins then `<agentDir>/agents` (a user file wins); frontmatter `name`, `description` (both required), `readonly` / `access: read-only`, `tools`, `model`, `thinking`, body = prompt; `/subagent-config`'s user copy | built-ins moved to `pi-runtime/agents/` (shipped `<runtime>/agents/`); loader `discoverAgents`, `updateAgentConfig` in `tools/subagent.ts`; engine `crates/engine/src/pi/subagents.rs` lists `<runtime>/agents` (pi-agent-squad's own on a Runtime up to 1.5.2.6) | `subagent.test.mjs` (profiles); engine `builtins_come_from_the_runtimes_agents_dir_or_an_older_runtimes_squad`, `the_shipped_builtins_parse`; staged (the planner's prompt, tools and thinking reach `StartSubagent`) |
| §15.4's gap, a Claude child ignoring its profile | closed since phase 3 step 2 (§15.8): both runtimes send the profile through `StartSubagent`, the engine persists it (`ChildAgentProfile`) and each child's runtime applies prompt and tools (Pi `--append-system-prompt` / `--tools`, Claude `appendSystemPrompt` / start config `tools`); unchanged here | harness `tests/claude.rs` child tools + prompt, engine `a_native_child_runs_its_profile_at_its_parents_effort_and_closes_when_idle` |
| Model options (`model-options` patch): `model` / `thinking` for one run; a model resolved against the parent's launchable models (scoped, then the authenticated registry; a bare id when one provider offers it; ambiguous or unknown refused with the list, at most 40); a thinking-only call keeps the parent's model | `resolveLaunchAgent` / `resolveRequestedModel` in `tools/subagent.ts`; Pi passes its models through the call context (`contextOf` in the extension); the Claude runtime has no registry, so `provider/model` as given (as before) | `subagent.test.mjs` (model options); staged parent (`script/m` resolved, `thinking: low`) |
| Delegation section (`prompt-options` patch): the guard by default, the orchestrator prompt after `/orchestrate on` (entry `orchestrator-mode`), once; appended through Pi's prompt options, or the forced prompt when an earlier handler forced one | `delegationSection` / `orchestratorMode` / `orchestrateCommand` in `tools/subagent.ts`, the prompt in `tools/subagent-orchestrator.md`; Pi: `before_agent_start` → `appendSystemPromptSection`; Claude: the driver's `promptSection`, after the tools' addendum (new: 0.4.10 had it through the bridge, the native runtime had none since phase 2a) | staged (the prompt-options cases through Pi's own runner; a real Pi turn "guarded" / "orchestrating"); `subagent.test.mjs`; `claude-driver/subagents.test.mjs` (Claude: guard, orchestrator from the sidecar, none in a child) |
| A child never delegates further (the squad's child mode registered only the messaging tools) | `isChildRun` (`PI_SUBAGENT_ROLE=child`): the Pi extension registers only the child's messaging tools; `claude-driver/runtime.ts` offers no `subagent` and no section to a child (new on Claude: a child with an empty profile tool list could delegate) | fixture's child (no `subagent`, no section); `subagent.test.mjs`; `claude-driver/subagents.test.mjs` |
| `request_permission` beside a child's file tools (`permission-tool` patch) | the patch only covered the squad's own local processes (its fallback and resident pool), which are gone; every child is a child chat whose allowlist the engine builds with `with_permission_tool` (`crates/harness/src/pi/spawn.rs`, Pi and Claude children), unchanged | harness `tests/pi.rs` `subagents_with_file_tools_can_request_permission` |
| Background runs (`async: true`) and the outbox: `agent-squad-task-state` v1 records (validated as the squad validates them), the result owed until handed over, delivered as a `pi_subagent_background_event` steer (`triggerTurn`), recorded `resultInjected` once Pi's branch holds the message (the squad's dedupe barrier) | `launchBackground`, `recover`, `handOver` in `tools/subagent.ts`; records, delivery ids, messages in `tools/subagent-tasks.ts` (plus an optional `childChatId`); Pi's store = the session branch, Claude's = the sidecar | `subagent.test.mjs` (background on an idle parent; the parent's process ends and the next one delivers once; squad-written records; a failure owed; retry); `claude-driver/outbox.test.mjs`; staged parent (the result after the turn ended; across two Pi processes of one session, once) |
| The inspector's board `cypher.subagents.v1` with `childChatId` (sync/async/message rows, progress tail, model, 10 s heartbeat, bounds) | `tools/subagent-status.ts` (the squad's `cypher-status.ts`, sink per runtime): Pi `ctx.ui.setStatus` in RPC mode; Claude the `subagentStatus` event (new: Claude parents had no board) | vector `protocol/vectors/subagent-status-v1.json`: JS publisher (`tools/subagent-status.test.mjs`), Pi parse (`subagent_status_vectors`), Claude decode (`a_subagent_status_line_decodes_as_the_pi_harness_reads_it`), shipped decoder (`old_client_decode` `every_board_snapshot_decodes_with_the_shipped_subagent_run`), engine `it` `the_shared_boards_snapshots_mirror_onto_the_session_row`, iOS `testTheSharedBoardsSnapshotsProjectRunForRun`; staged parent (the board over RPC) |
| Messaging between a parent and its running children: a child's `send_message` / `read_inbox` / `reply_message`, the parent's `send_message` / `reply_message`, the file channel and its hardening, the router (retries, expiry, deadlock prevention), routed messages as steers into the child chat | `tools/subagent-messages.ts` (the squad's `message.ts`, `wait-graph.ts`, `active-runs.ts`); Pi (`inject` = `sendMessage` of `pi_message_request`); Claude parents and children since §15.16 (`inject` = `Driver.deliver`) | `subagent.test.mjs` (a child asks the parent and gets the reply; the parent steers a running child; unknown / no live run; a sync child's wait refused as a deadlock); fixture (both sides' tools) |
| Commands `/orchestrate`, `/subagents`, `/subagent-config`, `/subagent-retry` (completions), `/subagent-status` | registered by the Pi extension; their text and logic in `tools/subagent.ts` (since §15.16 one table, `SUBAGENT_COMMANDS`, and `feature.command`, which the Claude driver answers too, all but `/subagent-config`) | fixture (names, descriptions); staged (`/subagents`, `/orchestrate on`, `/subagent-status` over RPC); `subagent.test.mjs` (retry, status, list, config write) |

**Not kept**, with the reason: the squad's terminal UI (running widget, session overlay,
shift+arrow navigation, the renderers of its two custom messages; Cypher runs Pi in RPC mode
and renders its own); its local child processes, both the fallback when the engine could not
host a run (the call now fails with the reason, as on the Claude runtime since phase 2b) and
the resident pool that answered messages to an agent with no live run (now "Subagent "x" has no
active process."); the `CYPHER_SUBAGENT_BRIDGE` version check in the Runtime (a Runtime with
this tool needs Cypher 0.4.11, whose engine has the bridge; the engine still sets it for older
Runtimes). Names kept on disk and on the wire, so earlier chats read as before: the entries
`agent-squad-task-state` and `orchestrator-mode`, the messages `pi_subagent_background_event`
and `pi_message_request`, the env `PI_SUBAGENT_*`.

**Behaviour that changed** (all tested above):

- *Pi:* a background run whose parent's Pi process ends (idle close, restart) is watched
  again by the next process of the chat, from the child chat's journal; pi-agent-squad marked
  it `interrupted` and its result was lost. What is owed is handed over once the first turn of
  that process starts (`agent_start`), so it follows the owner's prompt as a steer; the squad
  delivered at `session_start`, ahead of the prompt. A failed background run is recorded as owed
  too (the squad sent the error at once and recorded nothing to re-deliver).
- *Claude:* the delegation section and a child's "no further delegation" now hold on native
  chats as on Pi; a Claude parent publishes the inspector's board.
- *Settings → Agents* no longer lists pi-agent-squad among the curated packages, so subagents
  can no longer be switched off on Pi: the engine registers its own extensions again at every
  start, as it does the permission and translation extensions.

**Deleted:** the `pi-agent-squad` 0.9.0 package and `pi-compact-ui` 0.1.3 (only it pulled it
in) from `pi-runtime/package.json` and the lockfile; `patches/pi-agent-squad-cypher-host.mjs`
(+ `pi-agent-squad-cypher-host/package.json`), `-model-options.mjs`, `-permission-tool.mjs`,
`-prompt-options.mjs`; the staged suites `pi-agent-squad-model-options`, `-permission-tool`,
`-prompt-options` (898 lines with the patches); their four packaging steps and four test runs;
the engine's curated-package row. No Rust or Swift code was squad-specific beyond the
built-in profiles' path (now with the older Runtime's as fallback) and comments.

**Engine.** `cypher-subagents.ts` is one of the Cypher extensions registered once the active
Runtime carries it (`CYPHER_EXTENSIONS`); activating such a Runtime over one with the squad
drops the squad's `settings.json` entry by the retired-package rule
(`the_squad_gives_way_to_the_subagents_extension`), so no Pi process loads both (they register
the same tool and command names).

**Version gates.** A Runtime from this step must not reach a desktop without step 4's engine:
such a desktop prunes the squad (gone from the Runtime) and does not register the new
extension, so Pi chats would have no subagents. `minimumCypherVersion` is already 0.4.11 (§15.14)
and must equal the first desktop release carrying this step (the same rule as 4b's; raise it if
an earlier release point ships as 0.4.11 first). A step-4 desktop on Runtime 1.5.2.6 keeps the
squad (its built-ins listed from the squad's directory).

**Gates** (lean builds, one at a time): `cargo fmt --check` and workspace `clippy --all-targets
-D warnings` clean; cypher-harness lib 110 + claude 19 + mock 6 + pi 66 + shell_env 1;
cypher-proto 128 + 9 vector/decode tests; cypher-rpc 19 + 26 (2 ignored); cypher-doc 135 + 2 +
`old_client_decode` 3; cypher-engine lib 454 (2 ignored), `it` 360 + the 6 sandbox-only tests
(`repos_diffs_terminals`: `open_terminal_expands_a_project_less_chats_tilde_cwd`,
`rpc_terminals_open_in_the_chat_checkout`, `terminal_e2e_replay_live_resize_exit`,
`terminal_guards_input_size_and_cwd`, `diff_sync_publishes_and_updates_chat_branch`;
`device_routing::terminal_stream_proxies_over_the_relay`: `openpty` and the file watcher are
refused in the sandbox), which pass outside it (26 of 26 in those two modules); cypher-ui 1278
(1 ignored); `npm --prefix pi-runtime test` 530/0 and `scripts/check.sh runtime` green;
`swift-format lint --strict` clean; CypherTests 748 on the plan's iPhone 17 Pro (iOS 27.2)
simulator; `scripts/package-pi-runtime.sh`, every staged suite: 25 test invocations, 357 tests,
all pass (step 3: 27 and 347; the three squad suites and the cypher-host run went, the subagent
unit trio and `extensions/cypher-subagents.staged.test.mjs` came); `check-doc-links.py` clean.

**Not done here / open.**

- Nothing ran live (step 5): a Pi parent's two parallel subagents and a background result after
  the parent's idle close in a real instance, the inspector rows opening their child chats on
  desktop and iPhone, `/orchestrate` on a Pi chat, a Pi chat recorded by pi-agent-squad before
  the update recovering its owed result, and a Claude parent's board.
- ~~Claude parents: no messaging channel (a Pi child of a Claude parent still gets the messaging
  tools, whose messages nobody routes: a `send_message` with `wait` waits out its timeout; read in
  the code, not run), and
  no `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry` (the host lists only
  `compact` for native chats); a bridge chat whose Pi session had `/orchestrate on` moves to the
  native runtime with the guard.~~ **Closed in §15.16**: the driver's adapter
  (`claude-driver/subagents.ts`) starts the shared router and routes `inject` through
  `Driver.deliver`; a Claude child gets the child's messaging tools; the host lists the four
  commands and the driver answers them through the shared `feature.command`; `/orchestrate`
  takes effect from the next message (a note), not only from the next start. A bridge chat's
  Pi-session `/orchestrate on` is still not carried over (the native chat's sidecar starts
  without it; the owner turns it on again).
- (Inferred from the code, not run.) Downgrading to Runtime 1.5.2.6 after this step leaves `cypher-subagents.ts` in the agent
  settings (a path the old Runtime lacks) and the squad already marked offered, so it is not
  re-enabled.
- A user-installed copy of pi-agent-squad (an `npm:` source added by hand) would load beside the
  extension; nothing refuses it.
- pi-agent-squad declares no licence; its prompts (`agents/*.md`, the orchestrator prompt) and
  the ported code (the router, the board, the task records) now live in this repository. Its
  README names Cypher's protocol, so it appears to be the team's own; confirm before release.
- Found, not this step's: `scripts/ci/release.py` compares the Runtime's `plugins` with every
  dependency but `@earendil-works/*` and `@landstrip/*`, while the package script also leaves
  out the Claude driver's libraries (`@anthropic-ai/claude-agent-sdk`, `zod`, since phase 2a), so
  `release.py` would refuse this Runtime ("Runtime does not match the pinned package spec").
  Read in the code; `release.py` was not run. Fixed on `cypher/runtime-refactor-polish`
  (2026-11-28): both now take the plugins to be the dependencies that are Pi packages (a `pi`
  object in the installed `package.json`), and `release.py` derives them from the archive.

### 15.16 Refactor step 4b: subagents on Claude parents, as on Pi (2026-11-27)

On `cypher/runtime-refactor-work` (commit only, on top of §15.15's `d2a7b168`): `acf67448`,
`b1bd4979`, `25ad242a`, `d7cf1e85`, `27049f74`, and this text. It closes §15.15's two Claude
gaps, through the shared module: one implementation, two adapters.

**The driver's adapter.** `pi-runtime/claude-driver/subagents.ts` (`claudeSubagents`) is to the
driver what `extensions/cypher-subagents.ts` is to Pi; `runtime.ts` wires it, and the tests wire
the same function. A parent gets `subagent` plus the parent's `send_message` / `reply_message`
(`feature.messagingTools()`, so the tool's description carries pi-agent-squad's messaging
sentence again); a child chat (`PI_SUBAGENT_ROLE=child`) gets only the child's
`send_message` / `read_inbox` / `reply_message` (`childMessagingTools()`, the very descriptors
Pi registers in child mode). The driver gained four generic hooks (`DriverDeps.note`,
`command`, `closed`, beside `started` / `promptSection`); nothing in `driver.ts` knows about
subagents.

**Messaging.** The adapter starts the shared router with the tools (Pi's `session_start`:
`feature.start`, root per chat) and stops it when the driver closes (`closed` →
`feature.shutdown`). A running child's message to `main` is `inject`ed through
`Driver.deliver`, as a background result is: folded into a running turn, a turn of its own
when the chat is parked, never the owner's words (the judge's conversation does not get it);
the text is pi-agent-squad's (`[message from <address>] message_id=…`, with the
`reply_message` instruction), and the model's `reply_message` writes the reply the waiting
child reads. The parent's `send_message` steers a running child through the engine
(`QueueCommand`), as on Pi; a sync child asking main and waiting is refused as a deadlock, as
on Pi. A delivery the driver refuses (closing) throws, so the router retries and finally
answers the child with its delivery error (read in the code, not tested). Rust: a Claude child's start config `tools` (a
profile with a tool list) now adds the messaging trio as Pi's `--tools` does
(`crate::pi::MESSAGING_TOOLS`, `claude/spawn.rs`); the child-mode env (`PI_SUBAGENT_*`)
already reached the driver through `apply_profile_env`.

**Commands.** `tools/subagent.ts` now holds the commands' table (`SUBAGENT_COMMANDS`: names,
Pi's descriptions, which ones every runtime answers) and their logic (`feature.command`); the
Pi extension registers and answers through both (what Pi receives is byte-identical, the
registrations fixture). The Claude host lists `/orchestrate`, `/subagents`, `/subagent-retry`,
`/subagent-status` beside `/compact` (`ClaudeHarness::commands`, `NATIVE_COMMANDS`, now with
an optional hint: Pi's `get_commands` gives extension commands none), and the vector's
`nativeCommands` carries the same rows, so shipped clients list them through `ListCommands`
with no client change (they already group and badge these names for Pi chats). The driver
answers them as it answers `/fast`: the reply text and `Done` when no turn runs, a notice while
one does, an `Error` event for an error (`/subagent-retry` of an unknown run), and nothing
reaches Claude Code. `/orchestrate on|off` records Pi's `orchestrator-mode` entry in the
sidecar, and the engine's `PiSessionModes` for a native chat reads it from there
(`read_claude`, `transcript::sidecar_switch`), so the `/` menu's on/off badge shows it.
`/subagent-config` is not offered on native chats: it is Pi's interactive menu (dialogs
through `ctx.ui.select`); its result, a user copy of the profile, applies to every chat.

**When `/orchestrate` takes effect.** On Pi from the next prompt (the section is appended per
turn in `before_agent_start`). Claude Code's prompt is fixed for a session, and the SDK
documents more (`Options.systemPrompt.snapshot`, `sdk.d.ts` of 0.3.321): where system-prompt
recording is rolled out, the prompt is recorded at the conversation's first request and a
different `append` on a later resume is ignored until compaction. So "from the next start"
would not reliably apply it either, and restarting or resuming the Claude Code session would
not help; it would also end the chat's background jobs (D10) and its live subagent watches.
Not done. Instead the driver tells the model in-band: once the mode differs from the one the
model was last given, the next message the driver puts into Claude Code's input (the owner's
prompt, a background result, a child's message) carries a first text block,
`<system-reminder>` + "The owner turned adaptive orchestration on|off … replaces … in your
system prompt" + the section now in force (the orchestrator prompt or the guard)
(`delegationNote`). The prompt's own section still follows the sidecar at each start. Which
mode the model was given last is recorded in the sidecar (`cypher-delegation.given`, at the
chat's first message and at each note), so a later driver of the chat sends the note when a
toggle was not followed by a message before the driver closed, whether or not Claude Code
recorded the prompt; at worst (no recording, toggle before a restart) the note repeats what the
new prompt already says. A profile prompt that carries the orchestrator's (`--append` of the
section) gets no notes, as `delegationSection` gives it no section.

**Tests.** `claude-driver/subagents.test.mjs` (6, in `npm test` and the package run): the
vector's `nativeCommands` equal `SUBAGENT_COMMANDS`' answered rows; each command on a Claude
parent (texts equal the shared functions' and pi-agent-squad's, reply vs notice vs Error, the
sidecar entry, nothing pushed to Claude Code, `/compact` still passed through);
`/subagent-retry` starting a failed background run again; `/orchestrate` on → note at the next
prompt only, off before a close → the next driver's first message carries the guard's note,
the sidecar's record sequence, a resumed "on" chat starting with the orchestrator prompt and no
note; a Claude parent with a Pi child (the child's `send_message` with `wait` answered by the
parent model's `reply_message`, the parent steering the child, an unknown/idle target, the
sync deadlock refusal, the channel ending with the driver); a Claude parent with a Claude child
(a second driver in child mode: only the three messaging tools, Pi's descriptors, no section;
`send_message` with `wait` gets the parent's reply; the child passes `/subagents` to Claude
Code as Pi's child, which registers no commands). Rust: harness
`a_native_chat_lists_the_vectors_commands` (the four hint-less rows),
`a_child_run_carries_its_profile_prompt_and_tools` (the messaging trio, the `PI_SUBAGENT_*`
env); engine `a_native_chats_switches_come_from_its_sidecar` and the `it` test
`the_slash_menu_reads_and_sets_a_native_chats_fast_mode` (orchestrate from the sidecar);
cypher-ui `a_native_chats_menu_offers_its_hosts_compact` and iOS
`testANativeChatsMenuOffersItsHostsCompact` (the vector's rows grouped as a Pi chat's).

**Gates** (lean builds, one at a time): `cargo fmt --check` and workspace `clippy --all-targets
-D warnings` clean; cypher-harness lib 110 + claude 19 + mock 6 + pi 66 + shell_env 1;
cypher-proto 128 + 9; cypher-rpc 19 + 26 (2 ignored); cypher-doc 135 + 2 + 3; cypher-engine lib
455 (2 ignored), `it` 360 + the 6 sandbox-only tests of §15.15 (failed in the sandbox as
expected, not re-run outside it this step); cypher-ui 1278 (1 ignored); `npm --prefix pi-runtime
test` 536/0 and `scripts/check.sh runtime` green; `swift-format lint --strict` clean; CypherTests
748 on simulator C7911523; `scripts/package-pi-runtime.sh`, every staged suite: 26 test
invocations, 363 tests, all pass (`~/.cypher-development/runtime-refactor/package-step4b/`);
`check-doc-links.py` clean.

**Not done here / open.**

- Nothing ran live (step 5): a real Claude parent answering a child's message, the commands in
  both clients' `/` menus of a native chat, the note's effect on a real model.
- Whether Claude Code records the system prompt on the owner's account (the `snapshot`
  rollout) was read in the SDK's documentation, not observed; the note works either way. The
  same recording would also keep any other start-time change of the append (the owner's
  system prompt, memory) from reaching a resumed native chat; not this step's.
- A bridge chat's `/orchestrate on` (an entry in its Pi session) is not carried over when it
  moves to the native runtime: the chat starts with the guard, and the owner turns it on again.
- `/subagent-config` stays Pi-only (see above). `/subagent-retry`'s argument completions are
  Pi's alone (Pi's `get_commands` does not expose them either).
- Mid-turn, a command's text is a notice on Claude (the driver's `/fast` rule since §15.5); the
  Pi harness folds a command's notify during a run into the turn's text
  (`session/ui.rs`, `steer_call.is_command()`). Left as `/fast` has it.

### 15.17 Refactor step 5: final verification (2026-11-28)

On `cypher/runtime-refactor-work` from `209712b6` (equal to `cypher/runtime-refactor`), commit
only. Every gate from a clean target, then the live checklist in a private dev instance. Two
live items failed on real bugs; both are fixed in their own commits (below), with tests, and the
affected gates and live items were run again.

**Gates** (`cargo clean` first; lean builds, one cargo and one xcodebuild at a time):

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean (again after both fixes) |
| `cargo test --workspace --no-fail-fast` | 47 test binaries: 2,839 passed, 6 failed, 11 ignored. The 6 are the sandbox-only tests (`repos_diffs_terminals`: `open_terminal_expands_a_project_less_chats_tilde_cwd`, `rpc_terminals_open_in_the_chat_checkout`, `terminal_e2e_replay_live_resize_exit`, `terminal_guards_input_size_and_cwd`, `diff_sync_publishes_and_updates_chat_branch`; `device_routing::terminal_stream_proxies_over_the_relay`); outside the sandbox all 26 tests of those two modules pass. Per crate: cypher-harness 110 + claude 19 + mock 6 + pi 66 + shell_env 1; cypher-proto 128 + 9; cypher-rpc 19 + 26 (2 ignored); cypher-doc 135 + 2 + 3; cypher-engine lib 455 (2 ignored), `it` 360 + 6; cypher-ui 1,278 (1 ignored) |
| after the fixes | cypher-harness 110 + 19 + 6 + 66 + 1; cypher-engine lib 455, `it` 366 (all, run outside the sandbox) |
| `npm --prefix pi-runtime test` | 536 / 0 fail; 537 / 0 after the fix |
| `scripts/check.sh runtime` | green (536 + `bot-tools.test.mjs` 7); again after the fix (537 + 7) |
| `scripts/package-pi-runtime.sh`, every staged suite | 26 test invocations, 363 tests, all pass; after the fix 364, all pass (`~/.cypher-development/runtime-refactor/package-final/`, the post-fix package) |
| `swift-format lint --strict` (as `scripts/check.sh ios`, 331 files) | clean |
| CypherTests, one full run, simulator C7911523 (iPhone 17 Pro, iOS 27.2) | 748 tests, 0 failures |
| `python3 scripts/tests/check-doc-links.py` | clean |

**Setup.** Instance `runtime-refactor` in dev mode (`~/.cypher-development/dev-{engine,ui}-runtime-refactor`),
local Edge (`apps/edge`, `wrangler dev` on 27640), Claude Haiku 5.5 at Low on the owner's
subscription, permission control switched on (`SetPiPermissionSettings`, `enabled: true`). The
Runtime reached the instance through the engine's own update path, not `CYPHER_PI_RUNTIME_DIR`:
`CYPHER_PI_RUNTIME_BASE_URL` named a local manifest server. First the phase 3 engine binary
(`c5bcf468`, Claude chats on Pi's bridge by default, as on 0.4.10) on a fresh data dir installed
phase 3's Runtime package (1.5.2.6 with the bridge and pi-agent-squad) and made the legacy
chats; then this HEAD's engine found `package-final` (relabelled 1.5.2.7 in `runtime.json` and
the manifest, no `minimumCypherVersion` because HEAD still reports 0.4.10), installed it by itself
20 s after boot, and its activation removed the bridge, its web-search package and the squad
from Pi's `settings.json` and added `cypher-subagents.ts`. (A first attempt with
`CYPHER_PI_RUNTIME_DIR` switched between the two stage directories left the old paths in
`settings.json`, so Pi loaded the squad next to the new extension: `Tool "subagent" conflicts`.
That is a dev-override artefact: only an install prunes, as `prune_stale_managed_packages`
says.) No provider outside the Claude subscription exists on a fresh instance, so the Pi side ran
on a **mock provider**: a `models.json` provider `mocklm` (`openai-completions`) pointing at a
scripted local server that answers, issues tool calls written in the prompt, and logs every
request it gets. iOS: the `CypherDev` bundle on C7911523, driven by `ScreenshotRigUITests` in
`CYPHER_SHOT_BUNDLE` mode. Shots: `~/.cypher-development/runtime-refactor/shots/`; helpers, logs
and the mock: `…/runtime-refactor/step5/`.

**Live items.** *Seen* = observed live (screen, or the engine's/mock's/CC's records where named);
*tested only* = not observed live, covered by tests.

| # | Item | Result |
|---|---|---|
| §15.11-1 | iOS on a native chat | **Seen** (`ios-10a`–`ios-10e`): sent from the phone, the chat turned native on its first run; chip "Claude Haiku 5.5 1M · Low"; `ask_user` panel (Red/Blue) answered from the phone; a steer during `sleep 25` honoured ("Your colour is Blue." + "KIWI"); Stop during `sleep 120` ("Ran 1 command · 1 failed", no `sleep 120` left on the Mac). |
| §15.11-2 | Fork and Restart from here | **Seen.** Fork from the desktop (`b6-fork-1`, `b6-fork-2`): "legacy-bridge — Fork" answered TULIP-42 on its own CC session (`aeed8484…`). Restart from here from the phone (`ios-02-restart-b`): the message came back to the composer, resent, new CC session `6940c95e…` instead of `742a5c33…`. On the desktop two clicks on the hover icon only showed its tooltip through the dev driver (not pursued). |
| §15.11-3 | Compact | **Seen** (`s11-03-*`): `/compact` offered in the desktop `/` menu ("3% used") and on the phone (`ios-06-slash`); sent from the menu → "Context compacted". |
| §15.11-4 | Interrupt mid-tool | **Seen** from the phone (item 1). |
| §15.11-5 | `kill -9` of the driver | **Seen** (RPC + `s11-05-09-…`): driver found by `CYPHER_CHAT_ID`, its group (driver + CC child) gone after the kill; the next send resumed the same CC session `e6ee61c8…` and answered TULIP-42. |
| §15.11-6 | 15-minute bash | **Seen** (`s11-06-long-bash`): "Worked for 15m 10s", LONG-DONE. |
| §15.11-7 | Parallel subagents from a native parent | **Seen** (`s11-07-cc-parent*`): a Claude child with no model (ran `claude-code` / `claude-haiku-5-5` / Low, `claude-sdk`) and a Pi child on `mocklm/mock-1`, started in one message; the Claude parent's board lists both and opens them. |
| §15.11-8 | Background result after the parent's driver closed | **Failed, then fixed and seen** (Pi and Claude). Pi parent, Pi process SIGTERMed while its background child ran: the child chat got an `interrupt` and the next process delivered "[background subagent error] … aborted from its Cypher session". Fix `151b69c7`. After it: Pi (`b3-pi-background-after-fix`; mock log: "[background subagent done] …" right after the next prompt) and Claude (`s11-08-…`: driver SIGTERMed, child finished, the next send got "the background subagent (run 04ec501d) finished", quoted). |
| §15.11-9 | Claude → Pi → Claude | **Seen** (`s11-05-09-…`, mock log): pick `mocklm/mock-1` → "Continued on Pi from the earlier conversation"; the mock received the chat's bridge-era Pi session plus a `<cypher-handoff>` brief of the Claude turns (TULIP-42 in it); back on Haiku → "Continued on Claude Code from the earlier conversation", same CC session `e6ee61c8…`, answered KIWI-31 (given on the Pi side). |
| §15.11-10, B1 | Legacy bridge chat → native | **Seen** (`b1-legacy-handoff`): made by the phase 3 engine on Pi's bridge (one Haiku turn, "remember TULIP-42"), engine replaced, Runtime upgraded, no `harness-prefs.json`; the next send with the old client's pick (`pi` + `claude-bridge/claude-haiku-5-5`) ran natively (`claude-sdk`), "Continued on Claude Code from the earlier conversation", answered TULIP-42. |
| §15.11-11, B4 | Translation both ways, "请解释一下递归" | **Seen.** Claude chat (`b4-translation-claude`): sidecar `cypher-translation-input` `translated: "Please explain recursion."`, the answer shown in Chinese. Pi chat on the mock with Claude Haiku as the translation model (`b4-translation-pi`): the mock received "Please explain recursion.", its English answer came back in Chinese (`append` mode). |
| §15.11-12 | Fast mode from the `/` menu | **Seen** (`s11-12-*`): `/fast` toggled from the desktop menu → "Fast mode enabled."; the menu then reads `/fast` On (and `/orchestrate` On). The `extra_usage_disabled` warning was not looked for. |
| §15.11-13, B5 | Artifact publish and delete ask | **Seen** (`b5-artifact-*`): publish asked (Allow once), delete asked (Allow once); `https://claude.ai/artifact/UeHAHTdTnAmLVRvdDsqWXa` deleted ("the link no longer works"). |
| §15.11-14 | A Pi chat unchanged | **Seen**: `pi-plain` (made by the phase 3 engine on the mock) still `pi` / no runtime marker after the upgrade, and answers. |
| B2 | Pi web search on a non-Claude model | **Partly seen, mock only.** No non-Claude provider: `web_search` from the mock chat answered "The current model mock-1 (mocklm/openai-completions) does not support native web search … will not switch to another configured model" (the §15.14 rule). A model that searches with itself (GPT) was not available: **tested only** (`web-search.staged.test.mjs`). A first attempt read `PI_WEB_SEARCH_CONFIG` leaked from the agent session's own environment into the dev engine (see the pitfall below), not a product path. |
| B3 | Pi subagents on the new tool | **Seen** (mock Pi parent, `b3-*`, `ios-03-*`): two parallel sync children (no model → the parent's Mock LM 1, the B3 no-model case on Pi), a background child, the desktop inspector rows and the phone's (`subagent-open-<run>`) opening the child chats. Commands: `/subagents` and `/subagent-status` answered on the Pi chat and on a native chat (sent as typed text); `/orchestrate on`: on Pi the next request's system prompt carried the orchestrator prompt (mock log); on Claude the model answered "ON" quoting the note ("The owner turned adaptive orchestration on (/orchestrate on) for this chat."); the menus' On badge (`s11-12-slash-after`). A Claude parent answering a child's `send_message` (§15.16): **seen**, Haiku replied TEAL with `reply_message`, the child's result "Reply from main: TEAL". |
| B6 | Fork keeps the parent's parked driver; `/compact` in both `/` menus | **Seen**: driver pid of the parent alive before and after the fork (and after the fork's first run); `/compact` in both menus (items 3, `b6-slash-native-desktop`, `ios-06-slash`). |
| B7 | One-shots leave no `.jsonl` | **Seen**: the smoke project's `~/.claude/projects/<key>/` had 0 transcripts before; at the end 10 transcripts for 9 native chat sessions plus the session Restart from here replaced, none from titles, progress readings (the 15-minute run), handoff summaries or translation. An untitled chat got its title ("Tea Poem Verses") and the count went 10 → 11, its own session only. |
| B8 | Picker: 17 Claude models with names and effort chips | **Seen.** Host lists exactly `claude-driver/models.json` (17, same order) for `claude-code` and as `claude-bridge/*` in Pi's list; iPhone picker: 17 rows in the element tree, "CLAUDE SUBSCRIPTION", Thinking Low…Max (`ios-08-picker`); desktop: 15 of the 17 on screen across three scroll positions (`b8-picker-desktop*`, Opus 4.8/4.7 fell between captures), effort Low…Max, Default High (`b8-effort-desktop`). |
| B9 | `APPEND_SYSTEM.md` reaches a Claude chat | **Failed, then fixed and seen.** Set in Settings → Agents → System prompt (`b9-system-prompt-saved`); a new Claude chat said NONE, and a new Pi chat's system prompt (mock log) lacked it too. Fix `fb61ae87`. After it (engine restarted): the Claude chat quoted it (`b9-system-prompt-claude`), the Pi chat's system prompt carries it ahead of the memory section. |
| B10 | iOS: send, steer, answer, Stop; VoiceOver "Stop" | **Seen** (item 1); the button reads `identifier: 'composer-stop', label: 'Stop'` in the XCUI element tree (`ios-10d-running-tree.txt`), so VoiceOver gets "Stop"; not listened to with VoiceOver. |
| §15.13 | A real bridge chat moves on a fresh instance with no `harness-prefs.json` key | **Seen** (B1). |
| §15.14 | An old (0.4.10) desktop / iOS 51 starts a Claude chat that runs natively | **Wire shape only**: every Claude chat here was created and sent with the old clients' shape (`pi` + `claude-bridge/<id>`, by RPC) and ran natively; no 0.4.10 or build 51 binary was run. |
| §15.14 | A Pi chat with a Claude translation model translates through the one-off query | **Seen** with the mock in place of GPT (B4). |
| §15.15 | Pi parent: parallel + background after idle close; inspector rows on both clients; `/orchestrate` on Pi; a Claude parent's board | **Seen** (B3, §15.11-8; "idle close" stood in by SIGTERM, which runs the same `session_shutdown`). A Pi chat whose owed result pi-agent-squad recorded before the update: **tested only** (`subagent.test.mjs`, the squad-written records). |
| §15.16 | A real Claude parent answering a child's message; the commands in both menus; the note's effect | **Seen** (B3). Both clients list `/compact`, `/fast`, `/orchestrate`, `/subagent-status` by default; `/subagents` and `/subagent-retry` are listed by the host (`ListCommands`) but hidden by both clients' default command visibility (Settings → Commands), as on Pi chats. |

**Fixes (commit only):**

- `151b69c7` runtime: a background subagent's child chat outlives its parent's process. Cause:
  the shared feature's `shutdown()` (Pi's `session_shutdown`, and since §15.16 the Claude driver's
  `closed`) aborted every run's controller, and an aborted watch interrupts its child. Now a
  background run's watch is aborted with `SUBAGENT_DETACHED` (stop watching, no interrupt); a sync
  run, whose call dies with the process, is still interrupted. The outbox tests passed before
  because their fake engines ignored the interrupt: the Pi and Claude outbox tests now assert none
  was queued (the Claude one wires `closed` as the adapter does), plus a host detach test; all
  three fail without the fix. Gates re-run: npm 537, `check.sh runtime`, package 364.
- `fb61ae87` harness: the owner's system prompt rides beside the memory section on both runtimes.
  Cause: appending anything makes Pi skip `APPEND_SYSTEM.md`, and every ordinary run appends its
  memory section (memory is on by default), so Settings → Agents → System prompt never reached a
  chat with memory, on Pi since before this refactor and on the Claude runtime since §15.14 copied
  the rule. One rule now (`RunHostContext::appended_prompt_with_owner`): the owner's prompt stands
  in for a profile prompt the run lacks, then the memory section; a subagent's, bot's or memory
  pass's own prompt still replaces it (as Settings says). Pi writes it into the same temp file.
  Tests: the rule's cases (`tests/pi.rs`), the Claude start frame with memory (fails without the
  fix). Gates re-run: fmt, clippy, cypher-harness, cypher-engine. The release notes draft says it.

**Seen, not fixed:**

- The desktop composer's model chip showed the raw id (`claude-bridge/claude-haik…`, later
  `claude-haiku-5-5`, no effort) until the model picker was opened once; then "Claude Haiku 5.5 1M
  · Low". Cosmetic; the catalogue loads lazily. Not investigated.
- The desktop picker of a native chat showed only the Claude subscription group (no rail entry
  for the mock provider); the Claude → Pi switch of item 9 was made with an RPC pick. Not
  investigated whether the picker offers non-Claude models to a native chat.
- Dev pitfall: an agent session's own `PI_*` variables (here `PI_WEB_SEARCH_CONFIG` naming the
  installed app's file) reach a dev engine started from it unless scrubbed; the step's helper
  scripts scrub `CYPHER_*` and `PI_*`.

**Not done / not seen:** a real 0.4.10 desktop or iOS build 51 against this host; a Pi model that
searches with itself; VoiceOver speech; Fast mode's `extra_usage_disabled` warning; Restart from
here on the desktop (seen on the phone); the squad-recorded owed result.

**Leftovers:** instance data `~/.cypher-development/dev-{engine,ui}-runtime-refactor` (stopped;
the engine dir holds the installed Runtime, relabelled 1.5.2.8), `~/.cypher-development/runtime-refactor/`
(`package-final/`, `shots/` with 69 files, `step5/` scripts, mock, logs, gate logs,
`smoke-project/`), simulator "Cypher Refactor Step1" C7911523 (shut down). Deleted: the smoke
project's `~/.claude/projects/-Users-administrator--cypher-development-runtime-refactor-smoke-project/`
(21 files: 11 transcripts, 10 sidecars), Claude Code's scratch dir for it under
`/private/tmp/claude-501/`, the published Artifact (deleted by the chat, asked), the local Edge's
state (`apps/edge/.wrangler`) and its `node_modules` symlink, the earlier steps' `package-step*`,
and this step's intermediate Runtime stages and copies.

### 15.18 The background model service of helper completions (2026-12-11)

On `cypher/progress-model-service` (commit only). The engine's helper completions — progress
readings, automatic titles, Context recovery's summary and the handoff summary — were each a
one-shot run of a harness: on Pi a whole agent process per request (extensions, packages, 13
tools and a ~9K-character system prompt sent with every reading), on the Claude runtime a
driver process plus the Agent SDK's query. They now go to one long-lived process.

- **Service** (`pi-runtime/model-service.mjs`, packaged beside `provider-service.mjs`): loads
  Pi's model runtime once (`claude-driver/models.ts` `piModelRegistry`: `auth.json`,
  `models.json`, `models-store.json`, the bundled provider packages' registrations only), no
  agent loop, no tools, no session files. stdin/stdout JSON lines
  `{id, model, system, prompt, reasoning?, maxTokens?, timeoutMs?}` →
  `{id, ok, text | error}`; many in flight, answered as they finish. `claude-bridge/<id>` runs
  as the Agent SDK's one-off, tool-less `query()` (`features/claude-one-off.ts`, as the
  permission judge does), never the login's token against the API. Errors are generic (a
  provider's message is not passed on); loaded packages' console output is silenced. It exits
  when stdin closes.
- **Engine** (`crates/engine/src/session/model_service.rs`): owned by the registry
  (`ModelService::for_runtime`, `<current>/bin/node <current>/model-service.mjs`, cwd the
  Runtime root, the agent context's `CYPHER_*` variables removed). Started by the first request
  in its own process group with `kill_on_drop`; a process that ended fails the requests it held
  and the next request starts it again; stopped after 10 idle minutes; dropping the service
  kills the group. A Runtime without the file reports it unavailable.
- **Routing** (`crates/engine/src/session/helper_model.rs`): a Pi `provider/model` or a Claude
  subscription model (`claude-bridge/<id>`, or a bare CC id on the Claude runtime) goes to the
  service; no model (the harness default), the mock harness, any other harness, or a Runtime
  without the service runs the one-shot run as before. So there is no version coupling: an
  older Runtime keeps the old behaviour.
- **Model** (owner's option 3, then the owner's decision of 2026-12-13, agy round 8): titles and
  progress readings pick their model by one table-driven rule for every runtime
  (`helper_model::pick`; the table is `protocol/vectors/helper-model-v1.json`):
  1. this device's title model (Settings → Agents → Automatic titles), when set, wins, routed
     via `helper_model::route_title_model` (`antigravity/<id>` as a tool-less one-shot `agy` ACP
     session for Cypher's own UI titles/progress only — skipped on peer `ask_bot` chats —
     `claude-bridge/<id>` on the Claude runtime, everything else on Pi); if it fails (e.g.
     removed from the catalogue, missing credentials, error, or timeout), the device preference
     automatically switches back to `Automatic` (`model: null`, compare-and-swapped so a newer
     manual choice is kept) and that call immediately falls back to rule 2;
  2. else the smallest model of the chat's **current provider** that the table matches in that
     runtime's own model list: the Claude subscription's Haiku-class model on the Claude
     runtime; on Pi, the chat's `provider/` rows only (OpenAI and the ChatGPT subscription
     `mini` then `nano`, the Anthropic API `haiku`, Google `flash lite` then `flash`, any other
     provider — NewAPI gateways, Devin, … — the `*` row); on Antigravity `hydrogen`
     (Gemini 4 Hydrogen). Patterns match whole name tokens (`mini` is not in `gemini`);
     `compact`/`internal` variants are never picked;
  3. else the chat's current model itself. A title's last retry also takes the chat's model.
  Context recovery and the handoff summary keep their own explicit model (Settings → Context
  recovery), which never routes to agy.
- **Antigravity runs** (agy round 8; replaces round 7's A13 fallback to the smallest Claude
  model, and its "unserved" hint): an Antigravity chat's title or reading runs on **unmodified
  agy itself**, as a one-shot run of the agy harness — the driver's ACP session with agy, the
  supported interface (§16, Antigravity Additional Terms cl. 6) — never through the service.
  The run is held to no tools (the driver's hook denies every call), has no MCP servers and
  keeps no session. It writes a title or a progress line for Cypher's own page; nothing streams
  agy's output into another agent's loop, so agy is never a model proxy. agy's credentials are
  never read (`crates/harness/tests/agy_never_names_credentials.rs`). Cost: one short agy
  session (on the owner's agy quota) per title attempt and per progress reading. `agyUnserved`
  stays on the wire for older desktops and is never set.

Measurements and tests: `docs/development/progress-model-service.md`.

## 16. Runs refused at start; Antigravity's permission-control precondition (2026-12-10)

Antigravity fixes, step 3 (branch `cypher/antigravity-fixes`). Antigravity's own design is
`docs/design/antigravity.md`; this section records the runtime-wide rules this step added.

### 16.1 A run refused before any turn began keeps its steers (N3)

A run that ends **errored before any turn began** — no `SessionStarted`, no `Steered` boundary,
no agent output, only an `Error`, a `Notice` and its errored `Done` (projections and the
command list a runtime announces on launch don't count; `run_task.rs` `begins_turn`) — does
**not** re-dispatch the steers it took in while starting. This covers every runtime's
configuration or precondition refusal: Antigravity while permission control can't enforce, a
signed-out runtime, a missing or stale plugin, a peer run refused by the agy driver.

Why: the exit drain re-dispatched each orphaned steer as a fresh turn; the first re-dispatch was
refused the same way and took the remaining steers in as *its* steers, which it orphaned in turn.
Live (step 4, permission control off): ten re-dispatches and eight identical error cards in four
seconds. Now the steers' messages stay in the chat above the one refusal, the chat ends Errored,
and the owner resends once the cause is fixed.

The engine can't tell a precondition refusal from a child that crashed before it started: both
arrive as `Error` + `Done {errored}` with no `SessionStarted`. Both are treated alike. A transient
pre-start crash is what the startup retry (`try_startup_retry`, once, resume kept) is for; its
queued steers are no longer re-dispatched on their own. A run that started and then died mid-turn
still re-dispatches every steer it never confirmed (`turns::refused_start` tests both sides).

### 16.2 Antigravity says before the first send that it needs permission control

The agy driver refuses to start agy while Cypher's policy can't enforce (fail-closed:
`permissions.json` `enabled` and a working `landstrip doctor`). `GetAntigravityStatus` now
reports that precondition as `permissionControl`: `on`, `off` or `unavailable` (on, but no
sandbox here); absent from an older host, which clients read as "say nothing". The engine computes
it from the same two facts the driver checks (`rpc/antigravity.rs` `permission_control`).

A running agy driver keeps the permission-control setting it started with (`chatPermissions({enabled})` is read
at driver start): turning control off mid-chat does not loosen that chat, which stays enforced (fails closed); the
next driver start reads the new setting and refuses while control is off (agy round 6 N4).

Clients say it once, in neutral ink, with the way to turn it on (Settings → Permissions for that
device), using the same text (desktop `settings::antigravity::control_line`, iOS
`HarnessCatalog.antigravityControlNote`):

| where | desktop | iOS |
|---|---|---|
| Settings → Agents → Antigravity (Settings → Providers → Antigravity since 2026-12-13, antigravity.md §10) | a "Permission control" row + Open Permissions | — (the phone has no Antigravity settings; §Q7) |
| a chat on agy, or a pick onto agy | a status line above the composer + Open Permissions | a line above the composer + Permissions (new chats too) |
| the picker's Antigravity group | a line under the list, only for a chat not yet on agy | a line under the group, likewise |

The picker and the composer each fetch the status (no probe: files and `landstrip doctor`) when
the host's Antigravity rows load; the phone asks through the relay (`GetAntigravityStatus` is
forwardable and carries no chat content).

### 16.3 The tier

agy 1.5.25 sends the account tier with `session/new` as `_meta.antigravity.tier = {name, id,
upgradeUri}`, and the driver forwards that object as `agyModels.tier`. Rust read it only as a
string, so `AgyStatus.tier` was null on every real agy (the vector row and the fake agy both
used the string `"free-tier"`, so no test noticed). `agy::agy_tier` reads both forms. Settings
shows the name ("Signed in · Antigravity Starter Quota"); model rows keep the id
("Antigravity · free-tier"), which is the phone's picker detail.

## 17. Owner decisions of 2026-12-12 (agy round 5)

### 17.1 Antigravity runs subagents in the background by default

agy cuts every MCP tool call at 3 minutes (its own `callToolTimeout`; ACP's `McpServer` has no
timeout field, and agy is used unmodified). On an agy chat the shared `subagent` tool therefore
starts a call with no `async` in the background (`SubagentDeps.backgroundByDefault`, set only by
`agy-driver/subagents.ts`): it returns the run id at once, and the child's result reaches the
parent through the existing outbox — a prompt of its own when the parent is idle, a steer when a
turn is open. Its description and `async` parameter say so. `async: false` still waits; Pi and
Claude keep the synchronous default.

A Cypher call agy no longer waits for is **abandoned** and its handler aborted (`Driver.abandon`):
agy's `notifications/cancelled` (forwarded by `mcp-bridge.mjs` as `{type: "cancel", callId}`), the
MCP bridge's connection closing, agy marking the call `failed` while it runs, the turn ending, or
an interrupt. A sync subagent's abort interrupts its child chat (`QueueCommand interrupt`); a
running command is stopped.

### 17.2 Read-only subagent profiles keep bash, in a read-only sandbox (every runtime)

`readonly: true` on a profile (or `readonly: true` on the call; a call only tightens) reaches the
child as `StartSubagent.readOnly` → `ChildAgentProfile.readOnly` (on the row) →
`ChildRunEnv.read_only` → `CYPHER_SUBAGENT_ACCESS=read-only` in every runtime's profile env. The
policy library reads it (`policy/config.ts` `ACCESS_CAPS`, one row): every level's matrix gets
`write: deny` in all three zones, the level is capped at standard (full access would skip the
sandbox), `escalate` is `deny`, scratch space (temp dirs) stays writable, no command rule takes a
command out of the sandbox, and no write grant or rule widens the sandbox. Reads and sandboxed bash
are as the level allows. A profile with no flag is a writer (as before).

### 17.3 Steers back to the composer

§16.1's refused run no longer just leaves its steers in the transcript: their text rides the
chat's session notice (`SessionNotice.draft`, `returned_steers_notice`), and each client puts it
into that chat's composer once per notice while the notice is live (`restore_draft`: an empty
composer takes it; typed text stays and the draft follows a blank line; never twice). Vector:
`protocol/vectors/returned-steers-v1.json`. Attachments of returned steers are not restored.

### 17.4 The agy hook watchdog

The hook may wait up to 24 h for the owner (plugin 1.0.2), but a hook bridge that hears nothing
back while **no owner card is pending** fails the call (deny) after 2 minutes
(`agy-driver/hook-watchdog.mjs`, `CYPHER_AGY_HOOK_STALL_MS`). The driver tells every waiting hook
connection when an owner card opens and when none is left (`{"type":"owner","pending":…}`); the
bridge's clock stops meanwhile. A driver too hung to say so is timed from the request on. Note: a
reviewing-model decision counts toward the 2 minutes (only owner time is excluded).
