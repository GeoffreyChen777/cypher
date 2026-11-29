# Claude runtime prototype: results (runtime redesign, phase 0, step 1)

The design built on these results: [docs/design/runtimes.md](../../docs/design/runtimes.md).

Run on 2026-11-26, 08:54–09:42 UTC, on the shared Mac mini, with the owner's real Claude subscription (OAuth from the Keychain).

- **SDK:** `@anthropic-ai/claude-agent-sdk` 0.3.321, copied from the installed Pi runtime with `cp -c -R` (gitignored `node_modules/`). It bundles Claude Code CLI **2.1.321** (`claude-agent-sdk-darwin-arm64/claude`).
- **Model:** `model: "haiku"`, which init reports as `claude-haiku-5-5`.
- **Node:** 24.19.0. Its built-in type stripping runs the `.ts` files directly, with no tsx and no build.
- **Logs:** every SDK message, policy request and side-channel event is in `~/.cypher-development/runtime-redesign/<experiment>/<start-time>.jsonl`. Each line is `{t: wall-clock ms, iso, dt: ms since start, kind, data}`. Paths in the table below are relative to that folder.

Configuration used everywhere (`lib/session.ts`):

- `tools: ["WebSearch","WebFetch","Artifact","Read","Grep"]`.
- `mcpServers: { cypher: createSdkMcpServer(...) }`. This is an in-process SDK server (transport `sdk`); see "Why in-process MCP" below.
- `canUseTool` and `hooks.PreToolUse` both go to one `PolicyService` (`lib/policy.ts`).
- `includePartialMessages: true`.
- `settingSources: []`, plus `settings: { disableClaudeAiConnectors: true, enableArtifact: true }` and env `ENABLE_CLAUDEAI_MCP_SERVERS=false` (see surprise 1).
- `cwd = ~/.cypher-development/runtime-redesign/work/`.
- `permissionMode` left at `default`.

The prompt goes in as a never-ending `AsyncIterable<SDKUserMessage>`: one long-lived `query()` per chat.

## Verdict per risk

| # | Risk | Verdict | Evidence (log + key lines) | Implication for the design |
|---|------|---------|----------------------------|----------------------------|
| 1a | Per-token partial events | **pass** | `e1-streaming/2026-11-26T08-57-29-463Z.jsonl`: "count 1..40" came as 11 `stream_event` `content_block_delta/text_delta` events between 08:57:30.718 and 08:57:30.981 (`"1"`, `" 2 3 4 5"`, …). `ttft_ms: 850` is stamped on the first event. Each turn's first stream event and its `result` carry `user_message_uuid` = the uuid we sent. | Deltas are API-chunk granularity (a few tokens each), the same as the Messages API. The UI can bind a reply stream to the Cypher message by `user_message_uuid` without waiting for `result`. |
| 1b | tool_use / tool_result timing | **pass** | Same file: `assistant[tool_use mcp__cypher__exec]` 08:57:32.137, then PreToolUse 32.146 and canUseTool 32.160, `mcp.exec.start` 32.168, `mcp.exec.end` 47.185, `sdk.user[tool_result]` right after, next assistant text 48.115. | The full `assistant` message with the tool_use arrives about 10 ms before the policy calls. The engine can show "about to run" from the tool_use, then "running" from the MCP handler. |
| 1c | User message injected while a tool runs | **pass** (folded into the running turn) | Same file: injected "end your reply with BANANA" at 08:57:35.171 while `sleep 15` ran (32.168–47.185). The reply after the tool result, at 48.115, was `slept-ok\n\nBANANA`. One `result` only (08:57:48.134), with `user_message_uuids: [a0940069…, 54337e30…]` (both sends). No second turn within 60 s. | Mid-run messages are seen at the next model call after the running tool returns (a "steer"), not as a new turn. Cypher can map them through `user_message_uuids` on the `result`. `priority: 'now'/'next'/'later'` exists on `SDKUserMessage` but was not exercised. |
| 1d | `interrupt()` mid-generation, session still usable | **pass** | Same file: interrupt sent after the 5th text delta. `interrupt()` resolved at 08:58:50.228 (~100 ms). Partial assistant text `"**The Last Light on"` was emitted, then synthetic user text `[Request interrupted by user]`, then `result.error_during_execution` at 50.239. The next turn "still-alive" succeeded at 50.240 → 51.363. | An interrupt ends the turn as `error_during_execution` (no distinct "interrupted" subtype). The engine must remember that it interrupted, to label the turn. |
| 1e | `interrupt()` mid-tool, session still usable | **pass** | Same file: exec `sleep 40` started 08:58:52.588. Interrupt 2 s later; the MCP handler's `extra.signal` fired (`mcp.exec.abort` 54.599) and the child was killed. Then a tool_result "The user doesn't want to proceed with this tool use…", `[Request interrupted by user for tool use]` and `result.error_during_execution` 54.610. The follow-up turn succeeded (56.262); the model said the command "was stopped while it was running". | Cancellation reaches in-process MCP tools as an AbortSignal, so Cypher's exec/subagent tools can cancel real work on interrupt. |
| 1f | Resume after `kill -9` of driver + CC child, from a fresh process | **pass**, with one leak | `e1-kill-start/2026-11-26T08-59-19-788Z.jsonl` + `e1-kill-resume/2026-11-26T08-59-26-675Z.jsonl`. Turn 1 "secret word is PINEAPPLE". Turn 2 started exec `sleep 60`, and 3 s later SIGKILL hit the CC child (98457), exec's bash (98476) and the driver (98454). The transcript before resume ended with the `tool_use` and no result. The fresh process with `resume: <id>` kept the **same session id** and answered in 1548 ms: "PINEAPPLE. The last exec (`sleep 60; echo done-sleeping`) was interrupted before its result came back". CC added a synthetic `tool_result` "[Tool call interrupted: the session ended before this call's result was recorded…]" and an assistant "No response requested." to the transcript. **Leak:** the `sleep 60` grandchild survived as an orphan (pid 98477, ppid 1); I killed it by hand. | Context survives. What is lost of the in-flight turn is the tool's result (and any not-yet-flushed streamed text). The tool_use itself is persisted. The engine must own exec processes in their own process group and reap them on restart, and it should tolerate the two synthetic entries CC inserts on resume. |
| 2a | Policy sees every call: built-ins, MCP tools, secret Read | **pass for PreToolUse; partial for canUseTool** | `e2-policy/2026-11-26T08-58-12-721Z.jsonl`: PreToolUse fired for **every** call, always first: Read, Grep, Read(/etc/hosts), both secret Reads, WebFetch, WebSearch, `mcp__cypher__exec`, Artifact. canUseTool fired only for Read outside cwd (`/etc/hosts`), WebFetch, WebSearch, MCP tools and Artifact. **Read and Grep inside cwd were auto-allowed and never reached canUseTool** (1 policy call each). The secret `work/fake-secret.env` was seen only by the hook; it was denied there and the model got `PreToolUse:Read hook error: policy: secret files are off limits`. | The single policy entry point must be the **PreToolUse hook**, with canUseTool as the "ask the owner" path. A hook answer of `permissionDecision: "ask"` forces canUseTool even for an auto-allowed Read (step `read-secret-ask`: hook `ask` → canUseTool `deny`, model saw `policy (canUseTool): no`). Recommended: the hook decides allow/deny/rewrite; for "needs the owner" it returns `ask`, and canUseTool waits for the phone. |
| 2b | `updatedInput` rewrites a call, and the rewrite is what runs | **pass** (both entry points) | Same file: canUseTool rewrote exec `echo original` → `echo rewritten-by-policy`, and `mcp.exec.start` logged the rewritten command. PreToolUse rewrote Read `rewrite-me.txt` → `other.txt`, and the model got `OTHER-CONTENT (rewritten read)`. | Works, but the model notices ("I expected 'original'… the output may have been changed somewhere"). Prefer deny-with-reason, or tell the model in the result when the policy rewrote its call. canUseTool's input for Artifact carries internal `__artifact*` keys (`e5-tools`), so a rewrite must spread the original input, as `lib/policy.ts` does. |
| 2c | 10-minute wait inside canUseTool does not time out | **pass** | `long-wait10/2026-11-26T08-56-08-820Z.jsonl`: `policy.waiting` 08:56:10.539, `policy.decision` 09:06:40.532 (`waitedMs: 629993`, i.e. 10.5 min). `mcp.exec.start` 09:06:40.568, output `approved-after-wait`, `result.success` 09:06:41.535. | Phone-approval latency is fine with canUseTool. Extra check: a PreToolUse hook that answers after **75 s** with no matcher `timeout` was also honoured (`long-hookwait/2026-11-26T09-40-30-978Z.jsonl`: waited 75004 ms, then the deny reached the model). Long hook waits beyond 75 s were not tested, so keep long waits in canUseTool. |
| 2d | Which fires, in what order; do auto-allowed read-only tools skip canUseTool | **answered** | The order is always PreToolUse → (canUseTool if the permission system would ask) → tool. Two calls share `tool_use_id`. Auto-allowed (skip canUseTool): Read/Grep inside cwd (`additionalDirectories` would widen this). Not auto-allowed: Read outside cwd (canUseTool `decisionReason: "Path is outside allowed working directories"`, with `suggestions` of session allow rules), WebFetch, WebSearch, every MCP tool (including one annotated `readOnlyHint`, see 3b), Artifact publish and delete. | See 2a. |
| 3a | 15-minute MCP `exec` does not time out; stdout reaches the side channel live | **pass** | `long-exec15/2026-11-26T08-56-08-820Z.jsonl`: `mcp.exec.start` 08:56:10.552, `mcp.exec.end` 09:11:12.620 (`ms: 902068`), `result.success` 09:11:13.637 with the last line `finished`. All 90 `tick N <epoch>` lines were logged on the side channel as they were printed, every 10 s. Side-log time minus the line's own `date +%s` was 0.47 s on average and 0.98 s at most (that clock has 1 s resolution). Nothing was set: no `MCP_TOOL_TIMEOUT`, no server `timeout`. The SDK docs say in-process servers are "effectively unbounded by default". | Long execs are fine through an in-process MCP tool. Live output must go over Cypher's own side channel: progress notifications don't reach the model and don't extend timeouts. If a cap is wanted, set `createSdkMcpServer({ timeout })` explicitly. |
| 3b | 2 parallel `subagent` calls wait (different durations) and return independently | **partial → pass with `readOnlyHint`** | Without annotations (`long-parallel/2026-11-26T08-56-46-398Z.jsonl`): both tool_uses arrived in one response (08:56:48.011 / .191), but they ran **serially**: a 08:56:48.049–08:57:08.051, and b's permission was asked and b started only at 08:57:08.089. With `annotations: { readOnlyHint: true }` on the tool (`long-parallel-ro/2026-11-26T08-59-00-402Z.jsonl`): a started 08:59:02.163 and b 08:59:02.336. a's `tool_result` reached the stream at 08:59:22.184 (20 s) and b's at 09:00:02.350 (60 s). The final answer combined both. canUseTool was still asked for each. | Claude Code runs MCP calls of one message concurrently only when the tool is marked read-only. Cypher's `subagent` (and any tool meant to run in parallel) must carry `readOnlyHint: true`. This does **not** bypass canUseTool (verified), but every permission decision for those tools must then come from our policy service, not from CC's read-only heuristics. Each result is delivered as its own `tool_result` message when it finishes. |
| 4a | `forkSession` from an earlier point; the model doesn't know later turns | **pass** | `e4-fork/2026-11-26T08-59-00-401Z.jsonl`: 3 turns (Alpha, Bravo, Charlie). `forkSession(sid, {dir, upToMessageId: <turn-2 assistant uuid>})` + `resume` answered "Alpha, Bravo". The original afterwards answered "Alpha, Bravo, Charlie" under the same id `efe9820b…`. | Fork is a cheap local file copy: `forkSession()` took about 7 ms. |
| 4b | `resumeSessionAt` (+ `forkSession: true`) | **pass** | Same file: `resume: sid, resumeSessionAt: <turn-2 assistant uuid>, forkSession: true` gave the new session `1edfeec1…`, answering "Alpha, Bravo". | "Edit turn N" = resume at turn N−1's last assistant uuid with `forkSession: true`, then send the edited text. `resumeDropsTurn` exists to validate the drop (not exercised). |
| 4c | Mapping Cypher messages ↔ CC uuids | **pass** | Same file, `uuids_per_turn` and `transcript`. **The `uuid` we set on a sent `SDKUserMessage` becomes the transcript entry's uuid** (all 3 present, `inTranscript: [true,true,true]`; same in `e1-kill`). With `extraArgs: {"replay-user-messages": null}` it is echoed back as `type:"user", isReplay:true, uuid:<ours>`. Assistant messages get CC-generated uuids and carry `user_message_uuid: <ours>`. `result` has its own uuid plus `user_message_uuid(s)`. `forkSession(upToMessageId: <our user uuid>)` also works; that fork ends on the user message, and the next send was merged with it (answer "Alpha, Delta" after "Correction: the dog is named Delta"). | Use Cypher's own message id (a UUID) as the `SDKUserMessage.uuid`; no lookup table is needed for user messages. Store the last assistant uuid of each turn (from `assistant.uuid` where `user_message_uuid` = ours) as the fork point. Forks re-map every uuid ("fresh UUIDs"), so a fork needs its own mapping. Expect CC to insert synthetic entries (interrupt markers, resume tool_results). |
| 5a | Artifact publish on OAuth; URL / visibility; delete | **pass** (after enabling by env) | `e5-tools/2026-11-26T09-03-52-717Z.jsonl`. By default the Artifact tool is **missing** from init tools even though it is listed in `tools`: the binary gates it as `sdk_default_off` unless `CLAUDE_CODE_ARTIFACT=1`. With that env set, the publish of a 1-line dummy page returned `https://claude.ai/artifact/JB2mKy8iZW4LiUzE3c3dXK`, `audience: "owner"`, "private". **Deleted** at 09:04:04.113: `tool_use_result: {"artifact_delete":{"url":…,"deleted":true}}`, "Its link no longer works for anyone". Delete needs `CLAUDE_CODE_ARTIFACT_DELETE=1` (otherwise gated by flag `tengu_cobalt_plinth_alder`, default off). Enabling Artifact also adds the tools `ArtifactComments` and `ArtifactData`. | Artifact works on the subscription. Cypher must set `CLAUDE_CODE_ARTIFACT=1` (and `_DELETE=1` if it wants delete), and should `disallowedTools` the extra `ArtifactComments`/`ArtifactData` unless wanted. Publish and delete both go through canUseTool, so the policy can gate publishing. I did not independently fetch the URL after deletion; the evidence is the tool's own result. |
| 5b | WebFetch of a public page | **pass** | `e2-policy`: WebFetch `https://example.com` → "Example Domain" (PreToolUse 08:58:32.251, canUseTool .266, done 34.317). WebSearch also worked: `https://iana.org/domains/reserved`. | Built-in web tools work on OAuth and go through both policy entry points. |
| 5c | Bash/Edit/Write/Agent/Task unavailable with the `tools` allowlist | **pass** | `e5-tools`: init `tools` = `Artifact, ArtifactComments, ArtifactData, Grep, Read, WebFetch, WebSearch, mcp__cypher__exec, mcp__cypher__subagent, mcp__cypher__write_file`. Asked to list its tools, the model gave the same list. "Call Bash" → `NO-BASH`; "call Write and Agent" → `NO-WRITE, NO-AGENT`, with no tool_use emitted. Without the connector switches, init also listed 8 `mcp__claude_ai_Claude_Docs__*` tools (`e0-smoke/2026-11-26T08-54-49-816Z.jsonl`). | `tools` is a real allowlist for built-ins. Account-level claude.ai connectors bypass it and `settingSources: []`, so they must be switched off explicitly (surprise 1). `toolAliases: {Bash: "mcp__cypher__exec"}` exists if we want stray `Bash` calls routed to our exec (not exercised). |
| 6 | Latency, SDK vs today's bridge | **pass** (SDK faster) | Table below. `e6-latency-*/` logs. | Each warm SDK turn is about 0.3 s faster than the bridge (same model, thinking off). Cold start is 0.5 s faster. |

### Latency (ms, 5 runs each, prompt "Reply with exactly: ok", Haiku 5.5, thinking off)

| Measure | SDK median | min | max | Bridge median | min | max |
|---|---|---|---|---|---|---|
| Cold: spawn → init (SDK `system/init`; bridge: Pi rpc `get_state` answered) | 296 | 293 | 520 | 681 | 670 | 737 |
| Cold: spawn → first text token | 1506 | 1424 | 1587 | 1994 | 1955 | 2117 |
| Cold: spawn → turn end (`result` / `agent_end`) | 1532 | 1445 | 1617 | 2036 | 2000 | 2155 |
| Warm: send → first text token | 1074 | 1069 | 1851 | 1372 | 1270 | 1398 |
| Warm: send → turn end | 1091 | 1086 | 1866 | 1411 | 1310 | 1443 |

How each side was measured:

- **SDK:** `experiments/e6-latency.ts sdk-cold|sdk-warm`. A new `query()` each time for cold; one live session after a warm-up turn for warm.
- **Bridge:** installed Pi runtime 1.5.2.4, `pi --mode rpc --session-dir … --model claude-bridge/claude-haiku-5-5 --thinking off`. This is how `crates/harness/src/pi/spawn.rs` launches it, minus Cypher's extra `--extension`s. It used a **throwaway agent dir** (`~/.cypher-development/runtime-redesign/bridge-agent/`) whose `settings.json` loads only the `pi-claude-bridge` package, plus a copy of `claude-bridge.json`. The bridge spawns the owner's installed CC 2.1.326 (`~/.local/bin/claude`) for each turn, while the SDK uses its bundled CLI 2.1.321.
- Real Cypher loads 6 more extensions and 8 more packages, so its bridge cold start is slower than the figures above. The live agent dir was never used.
- The SDK's one 1851 ms warm outlier is a single slow API call.

## SDK API names actually used (0.3.321), and differences from the brief

These were used and work as the brief described:

- `query({ prompt: AsyncIterable<SDKUserMessage>, options })` → `Query`. I passed the iterable as `prompt`; `Query.streamInput(stream)` also exists, but the iterable is enough for a long-lived session.
- `Query.interrupt()`, which resolves to an interrupt receipt (`still_queued` uuids) on this CLI.
- `Query.close()`.

| Name in the brief | Actual name or behaviour |
|---|---|
| Options (general) | Used: `includePartialMessages`, `canUseTool`, `hooks: { PreToolUse: [{ matcher?, hooks: [cb], timeout? }] }`, `resume`, `resumeSessionAt`, `forkSession` (boolean option), `tools`, `mcpServers`, `settingSources`, `settings` (inline flag-settings object), `env` (**replaces** the child env entirely, so spread `process.env`), `extraArgs`, `thinking: { type: "disabled" }`, `stderr`, `cwd`, `model`. |
| Options that exist but were not exercised | `allowedTools`, `disallowedTools`, `toolAliases`, `additionalDirectories`, `resumeDropsTurn`, `sessionId`, `persistSession`, `sessionStore`, `prewarm()` / `startup()` (a parked spare process, ~230–260 MB), `Query.setPermissionMode`, `Query.reinitialize()` (redelivers pending `can_use_tool` after a transport gap). |
| `forkSession` | Both an `Options` boolean (fork on resume) and a standalone `forkSession(sessionId, { dir, upToMessageId, title })` → `{ sessionId }`. |
| Transcript access | `getSessionMessages(sessionId, { dir })`, `listSessions`, `getSessionInfo`, `deleteSession`, `renameSession`, `tagSession`. |
| canUseTool callback | Signature `canUseTool(toolName, input, { signal, suggestions, blockedPath, mcpServer: {name, source}, toolUseID, decisionReason, … })`, returning `{ behavior: "allow", updatedInput?, updatedPermissions? } \| { behavior: "deny", message, interrupt? }`. Key trust on `mcpServer.source === "sdk"`. |
| PreToolUse hook | Returns `{ hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "allow"\|"deny"\|"ask"\|"defer", permissionDecisionReason?, updatedInput?, additionalContext? } }`, or `{}` for no opinion. |
| MCP server | `createSdkMcpServer({ name, version, tools, alwaysLoad, timeout })` and `tool(name, description, zodShape, handler(args, extra), { annotations, alwaysLoad, searchHint })`. The handler's `extra.signal` is the cancellation signal. Tools appear as `mcp__<server>__<tool>`. |
| Timeouts | Per-server `timeout` (ms) or env `MCP_TOOL_TIMEOUT`; the default for SDK servers is unbounded. Hook matcher `timeout` is in seconds. |
| Message uuids | `SDKUserMessage.uuid` is settable by the host. `priority`, `shouldQuery` and `timestamp` also exist. |
| Artifact | Enabled by env `CLAUDE_CODE_ARTIFACT=1` (the SDK default is off); `CLAUDE_CODE_ARTIFACT_DELETE=1` enables delete. `settings.enableArtifact` alone is not enough. |

### Why in-process MCP (not stdio)

`createSdkMcpServer` runs inside the driver process. The tools share memory with the session driver: the side channel is a plain `EventEmitter`, pending subagents can be released by name, and the policy service is the same object. Cancellation arrives as an AbortSignal. Nothing has to be spawned or kept alive, and init reports `source: "sdk"`, which only the host can claim (a trust anchor for policy).

One cost: the tools die with the driver, so the driver process must be the engine-owned long-lived process. Stdio MCP is supported too, but there was no reason to prefer it.

## Surprises

1. **claude.ai cloud connectors leak in despite `settingSources: []`.** The owner's account connector "claude.ai Claude Docs" (8 tools) appeared in init. It needs env `ENABLE_CLAUDEAI_MCP_SERVERS=false` and/or `settings.disableClaudeAiConnectors: true`; both were set from then on. pi-claude-bridge already does the env one.
2. **canUseTool is not called for auto-allowed reads** (Read/Grep inside cwd), so it cannot be the only policy point. PreToolUse sees everything, and `ask` from the hook routes any call into canUseTool.
3. **MCP calls in one message run serially** unless the tool has `readOnlyHint: true`. The second call's permission is not even asked until the first returns.
4. **Artifact is off by default in SDK mode** (`sdk_default_off`), and turning it on adds `ArtifactComments` + `ArtifactData`. Its canUseTool input carries internal `__artifact*` fields (publish pin, delete target with `audience`, `askedIn`).
5. **`kill -9` orphans exec grandchildren** (the `sleep` survived with ppid 1). On resume, CC writes a synthetic interrupted tool_result and an assistant "No response requested." into the transcript.
6. **`system/init` is re-emitted at the start of every turn**, not once per process (`e1-streaming`: 6 inits for 6 turns). Don't treat it as "process started".
7. **Interrupts end as `result.subtype: "error_during_execution"`** with `errors: ["[ede_diagnostic] result_type=user … stop_reason=null|tool_use"]`, plus a synthetic user text `[Request interrupted by user]` (or `… for tool use`).
8. The model **notices policy rewrites** (it compared its own command with the output).
9. Haiku 5.5 thinks by default: `system/thinking_tokens` messages and `thinking` blocks appear. The latency runs used `thinking: { type: "disabled" }` on both sides.
10. Cold start is fast. The SDK reports `init` about 300 ms after `query()`, even without `prewarm()`.

## Not run, or only partly checked

- **Mid-generation `kill -9`** (as opposed to mid-tool) was not run. Expected loss: the unflushed partial assistant text of that turn.
- **`priority` and `shouldQuery` on injected messages** were not exercised.
- **The deleted artifact URL** was not fetched afterwards; the evidence is the tool's `deleted: true` result.
- **PreToolUse waits longer than 75 s** were not tested.
- **The bridge baseline** ran without Cypher's own extensions (see the latency notes).

## How to rerun

```sh
cd prototypes/claude-runtime
S=~/.cypher/pi-runtime/current/npm/node_modules
mkdir -p node_modules/@anthropic-ai node_modules/@modelcontextprotocol
cp -c -R $S/@anthropic-ai/{claude-agent-sdk,claude-agent-sdk-darwin-arm64,sdk} node_modules/@anthropic-ai/
cp -c -R $S/@modelcontextprotocol/sdk node_modules/@modelcontextprotocol/
cp -c -R $S/zod node_modules/
# Needs network + Keychain (OAuth): run outside any sandbox. Logs go to ~/.cypher-development/runtime-redesign/
./run.sh experiments/e0-smoke.ts             # init tools + one turn
./run.sh experiments/e1-streaming.ts         # 1a–1e
./run.sh experiments/e1-kill.ts start; ./run.sh experiments/e1-kill.ts resume   # 1f (then reap the orphan `sleep 60`)
./run.sh experiments/e2-policy.ts            # 2a, 2b, 2d, 5b
./run.sh experiments/long.ts wait10          # 2c  (~11 min)
./run.sh experiments/long.ts hookwait        # PreToolUse 75 s wait
./run.sh experiments/long.ts exec15          # 3a  (~15 min)
./run.sh experiments/long.ts parallel        # 3b without readOnlyHint
./run.sh experiments/long.ts parallel-ro     # 3b with readOnlyHint
./run.sh experiments/e4-fork.ts              # 4a–4c
./run.sh experiments/e5-tools.ts             # 5a, 5c (publishes and deletes one dummy artifact)
./run.sh experiments/e6-latency.ts sdk-cold  # also sdk-warm, bridge-cold, bridge-warm
```

The bridge runs need the throwaway agent dir `~/.cypher-development/runtime-redesign/bridge-agent/`. Its `settings.json` is `{"packages":["~/.cypher/pi-runtime/current/npm/node_modules/pi-claude-bridge"]}` (absolute path), plus a copy of `claude-bridge.json`. Never point `PI_CODING_AGENT_DIR` at the live `~/.cypher/pi-runtime/agent`.

The harness files:

- `lib/session.ts`: the session driver.
- `lib/policy.ts`: the stub policy service. Rules can allow, deny, rewrite, ask (hook only) or pass, each with an optional delay.
- `lib/cypher-mcp.ts`: the stub Cypher MCP server with `exec`, `subagent` and `write_file`, plus the side channel.
- `lib/log.ts`: the JSONL logger.

Total model spend: 46 SDK `result`s across all logs, summing to ≤ $0.073 of notional `total_cost_usd`. That figure overcounts, because the value is cumulative within a session, and these turns are on the subscription rather than billed per token. The bridge runs add 12 more tiny turns.

## Phase 2 probes (runtime redesign, phase 2a, 2026-11-26)

Run 15:49–15:52 UTC on the same Mac mini and subscription, same SDK 0.3.321 / CLI 2.1.321 (`node_modules/` cloned from the step-1 worktree), `model: "haiku"` except one Opus 5.5 turn (e). One experiment file, `experiments/e7-phase2.ts <probe>`; logs in `~/.cypher-development/runtime-redesign/phase2/e7-<probe>/<start-time>.jsonl` (`RR_LOG_ROOT=~/.cypher-development/runtime-redesign/phase2`), console output in `…/phase2/console/`. 14 short turns (SDK `result`s) in all. The design follows them in [runtimes.md §15.1](../../docs/design/runtimes.md); the wire they fed is [`protocol/vectors/agent-events-v1.json`](../../protocol/vectors/agent-events-v1.json).

| # | Question | Verdict | Evidence (log + key lines) | Implication |
|---|----------|---------|----------------------------|-------------|
| a | How an SDK MCP handler learns its tool_use_id | **answered: `extra._meta["claudecode/toolUseId"]`** | `e7-meta/2026-11-26T15-49-13-020Z.jsonl` `mcp.probe.extra`: keys `signal, sessionId, _meta, sendNotification, sendRequest, authInfo, requestId, requestInfo, taskId, taskStore, taskRequestedTtl, closeSSEStream, closeStandaloneSSEStream`; `_meta: {"claudecode/toolUseId": "toolu_01Dmd5cRMcioh3J8TcH4ymey", "progressToken": 2}` = the assistant `tool_use.id`. Same in `e7-hook150` (`toolu_01Rb2CffR1SjLexsYQ5VrF2N` = PreToolUse `toolUseID`). | The SDK adapter passes it as the handler's `toolUseId`; progress and the pid file key on it. The PreToolUse name+input fallback is not needed. |
| b | Does a PreToolUse `allow` skip CC's own canUseTool prompt | **yes** | `e7-allow/2026-11-26T15-49-20-012Z.jsonl`: hook `allow` for `Read /etc/hosts` (outside cwd) and `WebFetch https://example.com`, canUseTool set to deny everything: zero canUseTool requests, both tools ran ("##", "Example Domain"). `e7-hook150`: hook `allow` for an MCP tool, zero canUseTool. Control, `e7-meta`: hook `{}` for the same MCP tool → canUseTool was called. | The hook is authoritative: it must always answer allow/deny/ask (never `{}`), and canUseTool is only the owner-ask path. |
| c | PreToolUse waits beyond 75 s | **pass at 150 s** | `e7-hook150/2026-11-26T15-49-13-018Z.jsonl`: `policy.waiting` 15:49:18.225, `policy.decision` allow 15:51:48.225 (`waitedMs: 150000`), handler ran 15:51:48.249, `result.success` 15:51:49.283 "probe ok: late". No matcher `timeout` set. | Slow policy work (the judge) can run in the hook. Owner waits stay in canUseTool for its abort signal. |
| d | `CLAUDE_CONFIG_DIR` = a Cypher-owned dir with Keychain OAuth (D2); `sessionStore`/`persistSession` | **OAuth fails there → D2 falls back to `~/.claude`** | `e7-config/2026-11-26T15-50-23-713Z.jsonl`: with env `CLAUDE_CONFIG_DIR=…/phase2/cc-config` init said `apiKeySource: "none"` and the turn answered "Not logged in · Please run /login" (a `success` result). The transcript was written to `cc-config/projects/-Users-administrator--cypher-development-runtime-redesign-phase2-work/d8aa4906….jsonl`, not `~/.claude/projects`; resume by id in that dir found it (same id; still not logged in); `getSessionMessages` with the dir in the parent env read 4 entries; resume *without* the dir: `error_during_execution`, "No conversation found with session ID: d8aa4906…". sdk.d.ts: `persistSession: false` = nothing saved, no resume; `sessionStore` (@alpha) mirrors entries to an adapter *after* the local write under CLAUDE_CONFIG_DIR ("set it to /tmp for ephemeral local copy"), so it does not move the primary copy. | Transcripts stay in `~/.claude/projects/<cwd>/` (D2's fallback). A Cypher-owned dir would need a one-time `/login` into it (not tried: needs the owner). The wire keeps `configDir` (null). |
| e | Fast mode per session | **answered from types + live; not serving on this account** | sdk.d.ts: `Settings.fastMode`, `fastModePerSessionOptIn`; `Options.settings` is the flag-tier overlay ("e.g. `{ fastMode: true, effortLevel: 'high' }`"), live via `Query.applyFlagSettings`; init/result carry `fast_mode_state: 'off'\|'cooldown'\|'on'` and `fast_mode_disabled_reason` (`free, preference, extra_usage_disabled, network_error, unknown, not_first_party, disabled_by_env, model_not_allowed, sdk_opt_in_required, pending`); API usage has `speed: "standard"`. `e7-fast/2026-11-26T15-50-25-388Z.jsonl`: `supportedModels()` → `supportsFastMode: true` for default/opus (Opus 5.5), fable (Fable 5.2), claude-opus-5, claude-opus-4-8; absent for sonnet, haiku. Haiku with `settings.fastMode: true`: result `off`, reason `extra_usage_disabled`; after `applyFlagSettings({fastMode:false})`: reason `sdk_opt_in_required`; back to `true`: `extra_usage_disabled`. Opus 5.5 with `settings.fastMode: true`: init and result `off`, `extra_usage_disabled`. | The switch is `settings.fastMode` + `applyFlagSettings`; the driver reads `fast_mode_disabled_reason` and tells the owner why it is off. On this account fast mode needs extra usage enabled; "on" was never observed. |
| f | When a folded steer starts the next assistant message; `priority` | **answered** | `e7-steer/2026-11-26T15-49-27-029Z.jsonl` (`extraArgs: {"replay-user-messages": null}`), steer sent 2 s into `sleep 8`: `command_lifecycle {command_uuid: steer, state: queued}` at send (…70.642); tool_result …76.658; `user isReplay uuid=steer` …76.663; `command_lifecycle started` …76.664; `stream_event message_start` (new message id) …77.557; reply "slept-ok\n\nBANANA"; one `result` with `user_message_uuids: [first, steer]`, `completed` lifecycles for both. `user_message_uuid` on the post-steer frames stays the first uuid (the thinking_tokens frames) or is absent. `e7-steernow/2026-11-26T15-50-08-696Z.jsonl`, same with `priority: "now"`: the running tool was cancelled at once (tool_result …12.307), the first turn ended `success` with empty text and the first command `cancelled`; the steer then ran as its own turn (second `result`, `user_message_uuids: [steer]`), and the model re-ran the command. | The driver emits `Steered` on `command_lifecycle started` for a steer's uuid (no replay flag needed; step 1's e1-streaming had the lifecycle frames too). Steers go at default priority; `"now"` is an interrupt. `shouldQuery` not exercised. |

Also seen: a `rate_limit_event` with `status: "allowed_warning"`, `rateLimitType: "seven_day"`, `utilization: 0.88` on every turn (→ one `Notice` per threshold); Haiku 5.5 emitted thinking blocks after the steer even with `thinking: {type: "disabled"}`.

Rerun: `RR_LOG_ROOT=~/.cypher-development/runtime-redesign/phase2 ./run.sh experiments/e7-phase2.ts meta|allow|hook150|config|fast [opus]|steer|steernow` (outside any sandbox; create `$RR_LOG_ROOT/work` first). `config` leaves `phase2/cc-config/` behind.
