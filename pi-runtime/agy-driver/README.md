# agy-driver — Cypher's Antigravity runtime

Design: [docs/design/antigravity.md](../../docs/design/antigravity.md). Wire: the Claude driver's
JSONL (`protocol/vectors/agent-events-v1.json`) plus §4's additions; recorded ACP frames:
`protocol/vectors/agy-acp-v1.json`.

## How the engine runs it

```
<runtime>/bin/node <runtime>/agy-driver/main.mjs        # no arguments, stdin/stdout JSONL
```

- Env from the engine as for the Claude driver: `CYPHER_CHAT_ID`, `CYPHER_ENGINE_CLIENT_MODULE`,
  `CYPHER_PERMISSION_LEVEL`, `CYPHER_OWNER_WORDS`, `PI_CODING_AGENT_DIR` (the policy reads them).
  Optional `CYPHER_AGY_PLUGINS_DIR` (default `~/.gemini/config/plugins`).
- The driver itself sets `CYPHER_AGY_SOCKET`, `CYPHER_AGY_HOOK` (`agy-driver/hook-bridge.mjs`) and
  `CYPHER_AGY_NODE` (its own Node) in agy's env only; it clears them for the short-lived checks.
- Out first: `{"type":"ready","wire":{"major":1,"minor":1},"driver":"0.1.0","runtime":"agy"}`
  (agy's version is unknown until `start`; an untested agy version gives a warning Notice).
- Chat: `start {config}` → `sessionStarted {harness:"antigravity", …}` (or `plugin {state,want}`,
  or `auth {state:"signedOut", methods}`, or `error`+`done errored` for `peerRun: true`), then
  `send`, `interrupt`, `answer`, `level`, `close` as the Claude driver.
- Short-lived: one of `listModels {cwd, agyPath?}` → `agyModels` + `auth {signedIn}`;
  `signIn {method, cwd?, agyPath?}` → `auth`; `signOut {cwd?, agyPath?}` → `auth {signedOut}`;
  the process then exits 0.
- Start config keys read: `cwd`, `model`, `reasoning`, `sandbox`, `resume`, `forkFrom`,
  `appendSystemPrompt`, `mcpServers` (Claude's record form), `botToolsModule`,
  `memoryToolsModule`, `desktopToolsModule`, `agyPath`, `peerRun`, `nativeCommands`, `judgeModel` (`provider/id`, the
  reviewing model when the policy names none).

## Files

| File | What |
|---|---|
| `main.mjs`, `runtime.ts` | entry, real deps (policy, Cypher tools, judge via Pi's model runtime) |
| `driver.ts` | process model, ACP session, turns/steer/interrupt, socket, fail-closed layers |
| `acp-client.ts` | JSON-RPC over stdio |
| `mapper.ts`, `tool-kinds.ts` | ACP → wire lines; agy tool → `ToolCall` |
| `policy-host.ts` | the permission library's agy adapter (one table of agy tools) |
| `hook-bridge.mjs` | the plugin gate's body: stdin → socket → decision; any failure prints deny |
| `mcp-http.ts` | Cypher's in-process loopback Streamable HTTP MCP server for agy (default, zero extra process) |
| `mcp-bridge.mjs` | legacy stdio MCP server fallback (`CYPHER_AGY_MCP_STDIO=1` or HTTP fallback) |
| `fake-agy.mjs` | test fixture (not shipped) |

## Tests

```
node --test pi-runtime/agy-driver/mapper.test.mjs pi-runtime/agy-driver/driver.test.mjs   # in npm test
CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test pi-runtime/agy-driver/driver.staged.test.mjs
CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test pi-runtime/tools/policy-calls.staged.test.mjs  # agy half
```
