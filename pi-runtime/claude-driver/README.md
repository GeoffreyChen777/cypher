# Claude driver

The Claude runtime's Node driver (docs/design/runtimes.md §2, §3, §5.2, §6): one process per
chat, one long-lived Agent SDK `query()` whose prompt is a never-ending input iterable. The wire
is `protocol/vectors/agent-events-v1.json`.

## How the engine runs it

- Staged as `<runtime>/claude-driver/` by `scripts/package-pi-runtime.sh` (the `.ts` modules,
  `main.mjs`, a `package.json` that marks them ES modules). Spawn: `<runtime>/bin/node
  <runtime>/claude-driver/main.mjs`, no arguments, the env a Pi child gets, its own process group.
- The bundle's Node (24.24, type stripping on) runs the TypeScript as is; `main.mjs` resolves
  every bare import (`@anthropic-ai/claude-agent-sdk` 0.3.346, `zod` 4.6.7 — both direct
  dependencies of `pi-runtime/package.json` — Pi's tool factories, `typebox`) from
  `<runtime>/npm/node_modules`, also for the app-shipped bot/memory descriptor files.
  `PI_PACKAGE_DIR` defaults to `<runtime>/pi` (Landstrip).
- First stdout line: `ready {wire, driver, sdk, cli}`; then the engine writes `start`, `send`, …

## Files

| File | What |
|---|---|
| `main.mjs` | entry: module resolution into the bundle, then `runtime.ts` |
| `runtime.ts` | the real dependencies (SDK `query`, `createSdkMcpServer`, `tool`, zod, Pi's checked tools, Permissions, the judge's one-off `query()`) and the stdin/stdout loop |
| `driver.ts` | `Driver`: control frames, the input queue, options (§3), interrupt (own flag, 5 s fallback), resume, close |
| `mapper.ts` | SDK message → driver lines (pure; held to every `events[]` row of the vector) |
| `tool-kinds.ts` | tool name + input → `ToolCall` (held to `tool-kinds-v1.json`) |
| `claude-host.ts` | the policy library's Claude host: `ChatHost` (sidecar JSONL), `RequestHost` (dialogs → `policyAsk`), PreToolUse + canUseTool; `dialogUi`, the dialogs of `ask_user` (`../tools/ask-user.ts`) as `policyAsk`s |
| `pgroups.ts` | `bash` in its own process group, the pid file, `reaped` |
| `translation.ts` | translation's Claude adapter (`../features/translation.ts`, §7.1): the host, side-band frames as the Pi harness's AgentEvents, `ask_user` wrapped |
| `fast-mode.ts` | Fast mode's Claude adapter (`../features/fast-mode.ts`): sidecar state, `settings.fastMode`, `applyFlagSettings`, `fast_mode_state` notices |
| `models.ts` | the translation model: `claude-bridge/*` as a one-off `query()` (`../features/claude-one-off.ts`, shared with Pi's helpers), the rest through Pi's model runtime over the agent dir's files |
| `chat-modes.ts` | Cypher's prompt blocks and per-chat modes (docs/design/commands.md §1.2): the app's chat-rendering block and `/explain` (start config `chatRenderingModule`, `explainModule`), the project's context files through Pi's loader, `/scripts`; changes after the start told the model by note |
| `models.json` | the runtime's model list (ids, names, context sizes, effort ladders), which the host lists (§15.14) |

## The pid file (for the engine's sweep, §6.3)

`CYPHER_CLAUDE_PID_FILE` (set per chat by the engine; unset: a file under `os.tmpdir()`).
Append-only JSON lines, one `appendFileSync` each:

```
{"op":"spawn","pgid":48211,"pid":48211,"startMs":1796011200123,"toolUseId":"toolu_…","chatId":"…"|null}
{"op":"exit","pgid":48211}
```

`exit` is written once the group's leader has exited and the driver has SIGKILLed whatever was
left in the group. The engine sweeps every spawned-but-not-exited pgid on driver exit and at
boot (checking the pid's start time against `startMs`). The driver's own `reaped` frame lists the
groups it killed itself: on interrupt, a call's abort, close, SIGTERM/SIGINT/SIGHUP.

## The sidecar

Policy entries (`appendEntry`: chat grants, roots, created records) go to
`<CC config dir>/projects/<cwd, non-alphanumerics as ->/<session id>.cypher.jsonl`, next to CC's
transcript; held in memory until the first `system/init` names the session, read back on resume.

## Tests

- `mapper.test.mjs`, `driver.test.mjs` (fake `query()`): `npm --prefix pi-runtime test`.
- `artifacts.test.mjs`: Claude Code's `claude-artifacts` tools (CLI 2.1.341+). The table
  `../policy/claude-artifacts.ts` (allowed or off, per tool) must equal the server recorded signed in,
  `fixtures/claude-artifacts-tools.json`, and that recording must be of the installed CLI. After an
  SDK bump it fails until someone signed in to claude.ai runs
  `node pi-runtime/claude-driver/fixtures/record-artifacts.mjs` and gives each new tool a row.
- `driver.staged.test.mjs`: the staged driver boots from the bundle alone; the real SDK adapter
  converts every Claude tool's schema; Cypher's `codemode` runs in pi-codemode's real sandbox.
- `chat-modes.test.mjs` (fake `query()`): the exact appended prompt, `/explain`, `/scripts`,
  `codemode`'s nested calls on the direct calls' permission path.

## The appended prompt

`systemPrompt.append` is built once per start by `features/prompt-blocks.ts` `claudeAppend`, in
Pi's order: `FILE_REFERENCES`, the app's `CHAT_RENDERING`, the owner's (or a profile's) prompt
with the memory section, the Cypher tools' notes, the delegation section, the `/explain`
tracking block when on, then the project's context files as Pi's `<project_context>` section
(`loadProjectContextFiles`: the agent dir's `AGENTS.md`/`CLAUDE.md` and the cwd's, never an
ancestor's). Claude Code keeps a session's prompt for its resumes, so `/explain`, `/scripts` and
`/orchestrate` changes reach the model as a `<system-reminder>` note ahead of the next message.
- `modes.test.mjs` (fake `query()`): translation and Fast mode through the driver;
  `models.staged.test.mjs`: the translation model through the staged Pi's model runtime.
- `../tools/policy-calls.staged.test.mjs`: the parity suite's fake-SDK half.
