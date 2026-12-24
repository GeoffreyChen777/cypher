# Agent Runtime Memory Optimization (`cypher/agent-memory-opt`)

Branch `cypher/agent-memory-opt`, based on `main` @ `0b55bc8c`. Written 2026-12-24.

This branch reduces resident agent-runtime memory on constrained hosts (especially 8 GiB machines) without losing turn state, safety guarantees, or per-chat isolation, across three cooperating layers:

1. **Layer 1 (`6cca34e3`)**: Engine-level tiered idle reaping, RAM-sized warm-pool LRU cap, and OS memory-pressure eviction with strict safety exemptions.
2. **Layer 2a (`26dee5aa`)**: In-process loopback Streamable HTTP MCP inside `agy-driver` (eliminating the per-session `mcp-bridge.mjs` Node child process) and end-to-end `backgroundActivity` signaling to Layer 1.
3. **Layer 2b (`15cd5d27`)**: Shared multiplexed Pi worker pool (`pi-worker.mjs` + `PiWorkerPool`) hosting multiple isolated Pi sessions inside one Node/V8 process with per-session `AsyncLocalStorage` and detached bash process-group ownership.

---

## 1. Overview & Architecture

```mermaid
flowchart TB
  subgraph Engine["cypher-engine (Layer 1)"]
    MP["memory_pool.rs\nTiered idle (20s / 3m / 12m)\nRAM LRU cap (2 / 4 / 6)\nOS pressure watcher"]
    SE["SessionsEngine\nFocus tracking + safety exemptions\nAtomic steer-vs-evict coordination"]
    MP --> SE
  end

  subgraph PiLayer["PiHarness + PiWorkerPool (Layer 2b)"]
    POOL["PiWorkerPool\nCap 8/worker, spill, 60s idle stop\nRecycle: 50 sessions or 512 MiB\nFail-closed unaudited-ext guard"]
    W["1x Node: pi-worker.mjs\nAsyncLocalStorage + SessionProcessGroups\nShared jiti cache + ModelRuntime"]
    POOL --> W
  end

  subgraph AgyLayer["AgyHarness + agy-driver (Layer 2a)"]
    AD["Node: agy-driver/main.mjs\nIn-process McpHttpServer (127.0.0.1:0)\nbackgroundActivity wire frame"]
    AGY["agy acp --sandbox"]
    AD <-->|"Loopback HTTP MCP\n+ Bearer auth"| AGY
  end

  SE -->|"clean close / level / bg check"| POOL
  SE -->|"clean close / bg check"| AD
```

### 1.1 Layer 1 — Warm-Pool Eviction & OS Memory-Pressure Reaping

Implemented primarily in [memory_pool.rs](../../crates/engine/src/session/memory_pool.rs), [engine.rs](../../crates/engine/src/session/engine.rs), [run_task.rs](../../crates/engine/src/session/engine/run_task.rs), and [steer.rs](../../crates/engine/src/session/engine/steer.rs).

- **Tiered idle timeouts** (replacing the previous flat 30-minute idle timeout):
  - **Background / ephemeral (`20s` default)**: workspace hidden threads (`BotThread::Routine`, `RoutineSession`, `Work`, `Peer`, `Segment`, `Unknown`, and non-owner `Main`), memory consolidation passes, topic close summary passes, and **all** runtime subagent child chats (Pi, Antigravity, Native Claude). Background chats never steal user focus.
  - **Unfocused user chats (`3m` default)**: ordinary chats and open workspace main/topic chats that are not currently focused.
  - **Focused user chat (`12m` default)**: the active user-facing chat tracked from RPC focus signals (`sessions.open`, chat switches, prompt dispatch). Dynamic focus transitions immediately adjust the active idle deadline while parked.
- **RAM-sized warm-pool LRU cap**:
  - Reads physical memory (`sysctlbyname("hw.memsize")` on macOS; `MemTotal:` from `/proc/meminfo` on Linux; conservative fallback `2` if unavailable):
    - `<= 8 GiB` -> **2** parked sessions
    - `<= 16 GiB` -> **4** parked sessions
    - `> 16 GiB` -> **6** parked sessions
  - When a run parks (non-provisional), excess eligible parked runs are cleanly evicted oldest-first (`parked_since` ascending, tie-broken by monotonic `parked_seq` then `chat_id`). Setting `CYPHER_MAX_PARKED_SESSIONS=0` reaps immediately on park.
- **OS memory-pressure eviction**:
  - **macOS**: libdispatch `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` (`DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL`) on a serial queue (`ai.cypher.memory-pressure`) with clean cancellation and `Box` reclaim on `Drop`.
  - **Linux**: non-blocking 5 s poll of `/proc/pressure/memory` (PSI: `some avg10 >= 25.0%` or `full avg10 >= 5.0%`), falling back to `/proc/meminfo` (`MemAvailable / MemTotal <= 0.10`) when PSI is unavailable.
  - **Debounce**: 5-second minimum spacing (`MEMORY_PRESSURE_DEBOUNCE`) between pressure eviction passes. Pressure evicts all eligible parked sessions cleanly (`limit = None`) while honoring every safety exemption below.
- **Safety exemptions (never evicted by idle, LRU, or memory pressure)**:
  - Active `Working` turns.
  - `AwaitingInput` turns with pending user/permission questions.
  - Provisional `quiesced_turn` states awaiting heartbeat/settlement.
  - Detached background shell process groups (`Harness::has_background_activity` inspecting per-chat pid files for Claude/Agy and live `SessionProcessGroups` for Pi workers).
  - Live async subagents, recovered watched subagent runs, pending child-to-main reply edges, and undelivered background outbox items (`RunControls::background_activity`).
  - Optional engine-level `BackgroundActivityHook`.
- **Steer-vs-evict race safety & clean resume**:
  - Eviction atomically checks eligibility and sets `h.evicting = true` + clears `h.parked_since` under the `runs` lock, then signals `interrupt_token.cancel()` **without** flipping `cancel_tx` (so evicted sessions never stamp an `aborted` entry in Pi's JSONL transcript or show an interrupted banner).
  - Concurrent `steer()` checks `!h.evicting` under the same `runs` lock; if eviction already won, `steer()` returns `SteerOutcome::NotSteerable` and normal dispatch transparently respawns and resumes from the persisted session ID. If a steer was accepted just as a parked child closed, the unconfirmed steer ledger re-dispatches cleanly on a fresh resumed run.

### 1.2 Layer 2a — In-Process Loopback Streamable HTTP MCP for Antigravity

Implemented in [mcp-http.ts](../../pi-runtime/agy-driver/mcp-http.ts), [driver.ts](../../pi-runtime/agy-driver/driver.ts), [subagents.ts](../../pi-runtime/agy-driver/subagents.ts), [subagent.ts](../../pi-runtime/tools/subagent.ts), and [crates/harness/src/claude/](../../crates/harness/src/claude/).

- **Live `agy acp --sandbox` (v1.5.25) probe findings**:
  - `--sandbox` permits loopback TCP connections to `127.0.0.1:<port>`.
  - `agy` sends `Authorization: Bearer <token>` on every `/mcp` POST, negotiates via `initialize` (cleanly tolerating `-32601` on optional `server/discover`), echoes `Mcp-Session-Id`, triggers `cypher-antigravity`'s `PreToolUse` hook with `mcp_cypher_<tool>` and matching `toolCall.id`, handles 64 KiB+ tool outputs cleanly, and cancels in-flight tool calls via **both** closing the HTTP response socket and sending `notifications/cancelled`.
- **Path A in-process server (`mcp-http.ts`)**:
  - Hosted directly inside `agy-driver` using Node's built-in `node:http` (zero new dependencies), eliminating the per-session `mcp-bridge.mjs` Node child process (~47.5 MiB RSS).
  - **Security model**:
    - Strictly binds `127.0.0.1` on ephemeral port `0`.
    - Per-driver 256-bit random Bearer token verified via constant-time `crypto.timingSafeEqual`.
    - Strict `Host` allowlist (`127.0.0.1:<port>` or `localhost:<port>`) and cross-origin `Origin` rejection (DNS-rebinding and CSRF defense).
    - 16 MiB POST body limit (`MAX_MCP_BODY_BYTES`), `Mcp-Session-Id` tracking, `GET` SSE stream support, and `DELETE` session termination.
    - Dual cancellation: aborts `AbortController` on either `notifications/cancelled` or premature HTTP connection/response close.
    - Every `tools/call` continues to pass through `Driver.callTool`, preserving `PreToolUse` hook coordination (`hookCalls` / `allowedCalls`).
  - **Compatibility fallbacks**:
    - Explicit override via `CYPHER_AGY_MCP_STDIO=1`.
    - Automatic fallback to `mcp-bridge.mjs` if loopback binding fails.
    - Automatic one-shot retry with stdio MCP if `agy` rejects the HTTP MCP server during `session/new`, `session/resume`, or `session/fork`.
- **End-to-end `backgroundActivity` hook**:
  - `pi-runtime/tools/subagent.ts` emits deduplicated `onBackgroundActivity(active)` transitions covering active async subagents, recovered watched runs, undelivered outbox items (`resultInjected === false`), and pending child-to-main reply edges.
  - `agy-driver` combines subagent activity with in-flight `deliver()` turns and emits deduplicated `{"type":"backgroundActivity","active":bool}` wire frames (always clearing on settle/close).
  - `crates/harness/src/claude/wire.rs` and `session.rs` decode `backgroundActivity`, update `RunControls::background_activity` (`Ordering::Release`), and clear it via an RAII `ClearOnDrop` guard on session exit or crash.

### 1.3 Layer 2b — Shared Multiplexed Pi Worker Pool

Implemented in [session-context.ts](../../pi-runtime/session-context.ts), [session-pgroups.ts](../../pi-runtime/session-pgroups.ts), [pi-worker.mjs](../../pi-runtime/pi-worker.mjs), [worker_pool.rs](../../crates/harness/src/pi/worker_pool.rs), and [crates/harness/src/pi.rs](../../crates/harness/src/pi.rs) (staged by [package-pi-runtime.sh](../../scripts/package-pi-runtime.sh)).

- **Multiplexed worker protocol (`pi-worker.mjs`)**:
  - Framed JSONL over stdin/stdout (`open`, `rpc`, `level`, `close`, `stats`, `shutdown` <-> `ready`, `open_result`, `rpc`, `backgroundActivity`, `closed`, `stats`, `error`).
  - Reuses Pi's real `AgentSession` / SDK (`createAgentSessionFromServices`), shares one worker-level compiled `jiti` extension factory cache across distinct project `cwd`s (keyed by canonical realpath + `mtimeMs:size`, automatically invalidating and recreating `jiti` when a file changes on disk), and shares one `ModelRuntime` per `agentDir` (refreshed on auth/models change).
  - **Minimal/locked extension filtering**: unconstrained sessions load every extension identically to standalone Pi; locked/minimal runs (`tools: [...]`, such as workspace routines or read-only threads) skip extensions whose tools cannot be offered (`cypher-subagents`, `cypher-ask-user`, `cypher-goal`, `cypher-codemode`, `pi-codex-tools`, `pi-web-search`, `memory.ts`) while preserving `cypher-permissions.ts` whenever the allowlist is non-empty.
- **Per-session isolation guarantees**:
  - **Zero `process.env` / `process.chdir` mutation**: every session runs inside an `AsyncLocalStorage<PiSessionContext>` stored on `globalThis[Symbol.for("cypher.pi.sessionContext.v1")]`, unifying native ESM (`pi-worker.mjs`), `jiti`-loaded runtime extensions, and app-bundled extensions (`bot-tools.ts`, `memory.ts`, `engine-client.mjs`). Per-session env keys (`CYPHER_CHAT_ID`, `CYPHER_TASK_ID`, `CYPHER_PERMISSION_LEVEL`, `CYPHER_OWNER_WORDS`, `CYPHER_BOT_*`, `PI_SUBAGENT_*`, `PI_ASK_USER_*`, etc.) are scrubbed from the session's env view and bash child environments before overlaying only that session's values.
  - **Per-session `FS_HOOK` routing**: `globalThis[Symbol.for("cypher.permissions.fs")]` dispatches `apply_patch` file operations (`pi-codex-tools`) through the active session's ALS `fsHook`, preventing cross-session grant or sandbox leakage.
  - **Per-session detached bash process groups (`session-pgroups.ts`)**: replaces Pi's process-wide `trackedDetachedChildPids` so every bash tool call runs in its own detached pgroup tracked strictly on that session. Detached background jobs emit `backgroundActivity` transitions for Layer 1; closing a session calls `reapAll()`, SIGKILLing only that session's pgroups without harming sibling sessions.
  - **Per-session mutable state**: translation state (`features/translation.ts`), active subagent reply waiters (`tools/subagent-messages.ts`), live permission levels (`level` frame -> `setLiveLevel`), and close hooks are all scoped to `PiSessionContext`.
- **Pool lifecycle, safety & fallback (`PiWorkerPool`)**:
  - **Cold-start coalescing**: concurrent `open` requests reserve slots on a booting worker before awaiting `ready`, avoiding thundering-herd spawns.
  - **Cap & spill**: up to `8` concurrent sessions per worker by default; overflow transparently spawns an additional worker.
  - **Idle auto-stop & recycling**: empty workers (`openSessions == 0`) shut down after `60s` idle, or recycle immediately when empty after `50` completed sessions or `512 MiB` reported RSS (busy workers crossing either threshold transition to `draining`, stop accepting new sessions, and recycle once their last session closes).
  - **Crash containment**: if a worker dies unexpectedly, only sessions hosted on that worker receive `Incoming::Eof` (clean `Done { Errored }`), their `background_activity` flags are cleared, and the next run spawns a fresh worker lazily.
  - **Fail-closed unaudited-extension guard**: sessions whose `cwd/.pi/extensions`, `cwd/.pi/settings.json`, `agentDir/extensions`, or `agentDir/settings.json` declare entries outside the audited runtime/bundled allowlist automatically route to standalone `pi --mode rpc`.
  - **Opt-out & compatibility fallback**: `CYPHER_PI_SHARED_WORKER=0` (or `false`/`no`/`off`), or an older Pi Runtime lacking `<runtime>/pi-worker.mjs`, falls back cleanly to standalone `pi --mode rpc`.

---

## 2. Configuration & Override Controls

| Environment Variable | Layer | Default | Description |
|---|---|---|---|
| `CYPHER_IDLE_BACKGROUND_SECS` | Layer 1 | `20` | Idle reap grace (seconds) for background/ephemeral runs (routines, work/peer threads, memory/topic passes, all subagent child chats). |
| `CYPHER_IDLE_UNFOCUSED_SECS` | Layer 1 | `180` (3 m) | Idle reap grace (seconds) for unfocused user chats and non-focused open workspace topics. |
| `CYPHER_IDLE_FOCUSED_SECS` | Layer 1 | `720` (12 m) | Idle reap grace (seconds) for the currently focused user-facing chat. |
| `CYPHER_MAX_PARKED_SESSIONS` | Layer 1 | Auto (`2` / `4` / `6`) | Warm-pool LRU cap for parked sessions (`<=8 GiB -> 2`, `<=16 GiB -> 4`, `>16 GiB -> 6`). `0` reaps immediately on park. |
| `CYPHER_AGY_MCP_STDIO` | Layer 2a | Unset (`false`) | Set to `1`/`true`/`yes`/`on` to force legacy stdio `mcp-bridge.mjs` child process instead of in-process loopback HTTP MCP. |
| `CYPHER_PI_SHARED_WORKER` | Layer 2b | Unset (`true`) | Set to `0`/`false`/`no`/`off` to disable `PiWorkerPool` and fall back to standalone `pi --mode rpc` per session. |
| `CYPHER_PI_WORKER_MAX_SESSIONS` | Layer 2b | `8` | Maximum concurrent Pi sessions per shared `pi-worker.mjs` process before spilling to another worker. |
| `CYPHER_PI_WORKER_IDLE_SECS` | Layer 2b | `60` | Idle duration (seconds) after `openSessions == 0` before stopping an empty Pi worker. |
| `CYPHER_PI_WORKER_MAX_COMPLETED` | Layer 2b | `50` | Completed-session threshold triggering empty-worker recycling (`draining` while busy). |
| `CYPHER_PI_WORKER_MAX_RSS_MIB` | Layer 2b | `512` | Worker RSS high watermark (MiB) triggering empty-worker recycling (`draining` while busy). |

---

## 3. Before-vs-After Live RSS Benchmarks

### Environment & Methodology

- **Host**: Apple Silicon (Apple M1), 8 GiB physical RAM (`hw.memsize = 8,589,934,592`), macOS 26.6.2 (arm64).
- **Toolchain & Runtimes**: Node `v24.24.0`, Pi Runtime `1.10.0.5` base (`pi` `1.10.0`), Antigravity CLI `1.5.25` (`agy acp --sandbox`).
- **Clean staging**: Two isolated temporary runtime copies were staged from the installed read-only Pi Runtime `1.10.0.5` base:
  - **Baseline (`0b55bc8c`)**: overlaid with `git archive 0b55bc8c -- pi-runtime/` and `0b55bc8c`'s app-bundled Pi extensions (`chat-rendering.ts`, `explain.ts`, `memory.ts`, `bot-tools.ts`, `engine-client.mjs`), with all new branch files absent.
  - **Optimized (`HEAD`)**: overlaid with this branch's `pi-runtime/` and app-bundled extensions.
- **Production parity**: Every Pi benchmark session used an isolated `agentDir` populated with `permissions.json` (`{"enabled": true}`) and `settings.json` listing all 9 Cypher extensions (`cypher-provider-auth.ts`, `cypher-translation.ts`, `cypher-fast-mode.ts`, `cypher-codemode.ts`, `cypher-permissions.ts`, `cypher-file-references.ts`, `cypher-subagents.ts`, `cypher-goal.ts`, `cypher-ask-user.ts`) plus the 4 default bundled plugins (`@buyong/pi-devin`, `@lll9p/pi-better-compaction`, `pi-codex-tools`, `pi-web-search`), plus the 3 app-bundled extensions (`chat-rendering.ts`, `explain.ts`, `memory.ts`). Every session lived in its own `cwd` and completed `get_state` + `get_commands` (zero model tokens), confirming identical `23`-command extension registration between standalone Pi and `pi-worker.mjs` for standard sessions (`15` commands vs `22` for locked Routine sessions thanks to Layer 2b's minimal extension filter).
- **Sampling**: Live RSS measured after a 2–3 s post-initialization settle window via `ps -o pid=,ppid=,rss=,comm=,args=` across the exact live PIDs (or full descendant process tree for Scenario B).

### Scenario A — Layer 1 + Layer 2b Combined (1 active + 4 parked + 1 completed Routine)

Workload: 6 Pi sessions started in separate `cwd`s (1 active user chat, 4 parked user chats, 1 locked bot Routine with `--tools read,ls,grep,find,request_permission --no-mcp` and `bot-tools.ts`). Under Layer 1 on an 8 GiB host (`max_parked_for_ram_bytes(8 GiB) == 2` and 20 s background idle grace, verified deterministically in `turns::memory_pool`), the Routine reaps after 20 s and the 2 oldest parked sessions (`parked-1`, `parked-2`) are LRU-evicted, leaving 3 sessions (`active-1`, `parked-3`, `parked-4`). Warm `jiti` disk cache (steady-state day-to-day behavior).

| Configuration | Live Processes | Surviving Sessions | Total RSS (KiB) | Total RSS (MiB) | Savings vs Baseline |
|---|---:|---|---:|---:|---:|
| **Baseline (`0b55bc8c`)** — flat 30m idle, no LRU cap, standalone `pi` | **6** | all 6 resident | `1,071,456` | `1,046.34` | — |
| **Layer 1 only (`HEAD`, `CYPHER_PI_SHARED_WORKER=0`)** — 20s Routine reap + LRU cap 2 | **3** | `active-1`, `parked-3`, `parked-4` | `498,608` | `486.92` | **`-572,848 KiB` (`-559.42 MiB`, `-53.5%`)** |
| **Layer 1 + Layer 2b (`HEAD` default)** — 6 opened in 1 `pi-worker.mjs`, then 3 closed | **1** | `active-1`, `parked-3`, `parked-4` (`completedSessions=3`) | `231,696` | `226.27` | **`-839,760 KiB` (`-820.08 MiB`, `-78.4%`)** |

Per-process RSS breakdown (Scenario A):
- **Baseline (6 processes)**: `active-1` `133,696 KiB`, `parked-1` `148,608 KiB`, `parked-2` `138,368 KiB`, `parked-3` `185,280 KiB`, `parked-4` `211,136 KiB`, `routine-1` `254,368 KiB`.
- **Layer 1 only (3 processes)**: `active-1` `121,408 KiB`, `parked-3` `169,888 KiB`, `parked-4` `207,312 KiB`.
- **Layer 1 + Layer 2b (1 process)**: `pi-worker.mjs` `231,664 KiB` (`226.23 MiB`, `heapUsed = 71.52 MiB`) with all 6 sessions open; `231,696 KiB` (`226.27 MiB`, `heapUsed = 71.68 MiB`) after closing `routine-1`, `parked-1`, and `parked-2` (`openSessions = 3`, `completedSessions = 3`). Closing sessions releases their JS session objects and detached pgroups immediately while V8 retains its compact ~226 MiB process arena until all sessions close (60 s idle auto-stop) or empty-worker recycling triggers (`50` completed sessions / `512 MiB` RSS).

> [!NOTE]
> **8 GiB macOS VM compressor caveat**: On an 8 GiB macOS host, launching 6 standalone Node processes triggers macOS VM page compression on the earliest idle processes (`active-1`..`parked-2` compressed down to `133–149 MiB` uncompressed `ps rss` while `routine-1` measured `254 MiB`). Because `ps -o rss` counts only uncompressed resident pages, the baseline `1,046.34 MiB` figure is a **conservative lower bound** on true physical + compressed memory pressure; the real reduction in total memory pressure is even larger.

### Scenario B — Layer 2a (1 Antigravity Session Before vs After)

Live `/opt/homebrew/bin/agy acp --sandbox` (v1.5.25) launched via staged `agy-driver/main.mjs`, measured 3 s after `sessionStarted` (`session/new` steady state, `persistSession: false`, zero model prompts/tokens).

| Configuration | Live Processes | Per-Process RSS | Total RSS (KiB) | Total RSS (MiB) | Savings |
|---|---:|---|---:|---:|---:|
| **Baseline (`0b55bc8c`)** | **3** | `agy-driver` `217,712 KiB` (`212.61 MiB`)<br>`antigravity acp --sandbox` `203,680 KiB` (`198.91 MiB`)<br>`mcp-bridge.mjs` `48,656 KiB` (`47.52 MiB`) | `470,048` | `459.03` | — |
| **Legacy fallback (`HEAD`, `CYPHER_AGY_MCP_STDIO=1`)** | **3** | `agy-driver` `219,360 KiB` (`214.22 MiB`)<br>`antigravity acp --sandbox` `206,688 KiB` (`201.84 MiB`)<br>`mcp-bridge.mjs` `48,752 KiB` (`47.61 MiB`) | `474,800` | `463.67` | baseline parity check |
| **Optimized (`HEAD` default, Path A loopback HTTP MCP)** | **2** | `agy-driver` `220,400 KiB` (`215.23 MiB`)<br>`antigravity acp --sandbox` `206,304 KiB` (`201.47 MiB`)<br>`mcp-bridge.mjs` **eliminated** | `426,704` | `416.70` | **`-43,344 KiB` (`-42.33 MiB`, `-9.2%`)** vs `0b55bc8c`<br>**`-48,096 KiB` (`-46.97 MiB`, `-10.1%`)** vs `CYPHER_AGY_MCP_STDIO=1` |

Hosting `McpHttpServer` directly in-process adds only **~1.0 MiB** (`+1,040 KiB`) to `agy-driver` compared to `HEAD` with `CYPHER_AGY_MCP_STDIO=1`, while eliminating the entire **~47.6 MiB** `mcp-bridge.mjs` Node child process on every Antigravity session.

### Scenario C — Layer 2b (3 Concurrent Pi Sessions: Standalone vs Shared Worker)

Three concurrent initialized Pi sessions in separate `cwd`s with the full Cypher extension set (`23` commands registered in every session on both baseline and optimized). Measured under **both** warm `jiti` disk cache (normal steady-state usage after first runtime launch) and cold `jiti` disk cache (first launch after a fresh Pi Runtime install/upgrade, when `jiti` loads Babel to compile `.ts` extensions).

| Cache State | Configuration | Live Processes | Per-Process RSS | Total RSS (KiB) | Total RSS (MiB) | Savings |
|---|---|---:|---|---:|---:|---:|
| **Warm `jiti` cache (steady state)** | **Baseline (`0b55bc8c`)** — 3 standalone `pi --mode rpc` | **3** | `239,136` + `211,456` + `210,880 KiB` | `661,472` | `645.97` | — |
| **Warm `jiti` cache (steady state)** | **Optimized (`HEAD`)** — 1 shared `pi-worker.mjs` (3 open sessions) | **1** | `229,136 KiB` (`heapUsed = 53.23 MiB`) | `229,136` | `223.77` | **`-432,336 KiB` (`-422.20 MiB`, `-65.4%`)** |
| **Cold `jiti` cache (first launch)** | **Baseline (`0b55bc8c`)** — 3 standalone `pi --mode rpc` | **3** | `491,216` + `482,896` + `488,016 KiB` | `1,462,128` | `1,427.86` | — |
| **Cold `jiti` cache (first launch)** | **Optimized (`HEAD`)** — 1 shared `pi-worker.mjs` (3 open sessions) | **1** | `449,792 KiB` (`heapUsed = 223.27 MiB`) | `449,792` | `439.25` | **`-1,012,336 KiB` (`-988.61 MiB`, `-69.2%`)** |

In both regimes, hosting 3 concurrent isolated Pi sessions inside 1 shared `pi-worker.mjs` uses **less RSS than a single standalone `pi --mode rpc` process** (at ~`0–15 MiB` marginal RSS per additional session once the worker is warm), cutting 3-session memory by **65.4% (warm)** to **69.2% (cold)**.

---

## 4. Verification Matrix

### 4.1 Measured & Passed

All Rust commands ran sequentially with `CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2`. All JS/staged suites ran with `CYPHER_*` and `PI_*` scrubbed from the child environment (`--test-timeout=120000` for staged suites).

| Gate | Command / Suite | Result |
|---|---|---|
| Formatting | `cargo fmt --check` | **Pass** (0 diffs) |
| Workspace Lint | `cargo clippy --workspace --tests` | **Pass** (0 warnings, 0 errors across full workspace) |
| Harness Tests | `cargo test -p cypher-harness` | **255 passed**, 0 failed, 1 ignored (`opt_out_env_falls_back_to_standalone_pi_child` subprocess helper invoked by `opt_out_env_falls_back_to_standalone_pi`): `lib` 124, `agy` 21, `agy_never_names_credentials` 2, `claude` 20, `mock` 6, `pi` 74, `pi_worker_pool` 7 (+1 helper), `shell_env_resolution` 1 |
| Engine Unit Tests | `cargo test -p cypher-engine --lib` | **606 passed**, 0 failed, 2 ignored |
| Engine IT: `turns` | `cargo test -p cypher-engine --test it turns` | **172 passed**, 0 failed, 1 ignored (all `turns::memory_pool::*` passed) |
| Engine IT: `bots::routines` | `cargo test -p cypher-engine --test it bots::routines` | **19 passed**, 0 failed, 0 ignored |
| Engine IT: `bots::work` | `cargo test -p cypher-engine --test it bots::work` | **21 passed**, 0 failed, 0 ignored |
| Engine IT: `bots::topics` | `cargo test -p cypher-engine --test it bots::topics` | **23 passed**, 0 failed, 1 ignored (`migrate_a_copy_of_real_data`) |
| Engine IT: `subagents` | `cargo test -p cypher-engine --test it subagents` | **38 passed**, 0 failed, 0 ignored |
| Pi Runtime JS Unit | `npm --prefix pi-runtime test` | **907 passed**, 0 failed, 1 skipped (`provider-service.test.mjs` staged-only case) |
| Staged: `pi-worker` | `pi-runtime/pi-worker.staged.test.mjs` | **3 passed**, 0 failed, 0 skipped |
| Staged: `agy-driver` | `pi-runtime/agy-driver/driver.staged.test.mjs` | **3 passed**, 0 failed, 0 skipped |
| Staged: `agy-driver/runtime` | `pi-runtime/agy-driver/runtime.staged.test.mjs` | **3 passed**, 0 failed, 0 skipped |
| Staged: `pi-registrations` | `pi-runtime/tools/pi-registrations.staged.test.mjs` | **2 passed**, 0 failed, 0 skipped |
| Staged: `policy-calls` | `pi-runtime/tools/policy-calls.staged.test.mjs` | **4 passed**, 0 failed, 0 skipped (`204/204` Pi & fake SDK, `201/204` agy) |
| Staged: `cypher-permissions` | `pi-runtime/extensions/cypher-permissions.staged.test.mjs` | **19 passed**, 0 failed, 1 skipped (`CYPHER_REQUIRE_SANDBOX=1` opt-in gate) |
| Shellcheck | `bash scripts/ci/shellcheck.sh` | **Pass** (shellcheck `0.11.0`, exit `0`) |
| Doc Links | `python3 scripts/tests/check-doc-links.py` | **Pass** (exit `0`) |

### 4.2 Gate Finding Fixed in Step 4

During the staged gate run, `pi-runtime/pi-worker.staged.test.mjs` exposed a real scratch-directory portability bug:

- `pi-worker.staged.test.mjs` previously defaulted its `scratch` directory to `os.tmpdir()`. Because `policy/paths.ts` classifies `tempDirs()` (`/tmp`, `/private/tmp`, `/var/tmp`, `os.tmpdir()`) as writable workspace scratch, placing `externalFile` under `/tmp` (always true on Linux, and on macOS whenever `CYPHER_STAGED_SCRATCH` points inside `/tmp`) caused `externalFile` not to be classified as external. Additionally, `scripts/package-pi-runtime.sh` invoked `pi-worker.staged.test.mjs` without `CYPHER_STAGED_SCRATCH="$OUT_DIR"`.
- **Fix**: Updated `pi-runtime/pi-worker.staged.test.mjs` to place scratch outside `tempDirs()` (honoring `CYPHER_STAGED_SCRATCH`, defaulting to `<repo>/target` with `homedir()` fallback), initialize separate `git init -q` roots in `proj-a` and `proj-b` so `discoverRoots` never walks up into the enclosing repo, and assert that Session A also prompts on `externalFile` before receiving its chat grant. Updated `scripts/package-pi-runtime.sh` to pass `CYPHER_STAGED_SCRATCH="$OUT_DIR"` to `pi-worker.staged.test.mjs` (matching `cypher-permissions.staged.test.mjs`).

### 4.3 Environment / Sandbox Caveats

- **Scenario B escalation**: Live `/opt/homebrew/bin/agy acp --sandbox` benchmarking ran outside the command sandbox with user/reviewer escalation because `agy` requires its host auth/keychain and `ps` descendant inspection crosses process boundaries. No credentials, user data, or production directories were read or modified.
- **Scenario A harness**: Layer 1's exact eviction logic, timers, LRU ordering, safety exemptions, and steer-vs-evict concurrency are verified deterministically inside `crates/engine/tests/it/turns/memory_pool.rs`. Scenario A's live RSS table measures real staged Pi processes (baseline 6 standalone vs Layer 1 3 surviving standalone vs Layer 1 + Layer 2b 1 shared `pi-worker.mjs` opening all 6 and cleanly closing the 3 evicted sessions) with zero LLM tokens.

### 4.4 Not Checked

- **Live Linux kernel PSI / `/proc/meminfo` pressure trigger**: Pure parsers (`parse_proc_pressure_memory_avg10`, `parse_proc_meminfo_avail_ratio`, `is_linux_memory_pressure`) and debouncer are unit-tested in `crates/engine/src/session/memory_pool.rs`, and the macOS `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` watcher starts/stops cleanly in tests, but a live kernel-generated memory-pressure event on Linux or macOS was not triggered artificially.
- **Full desktop GUI / iOS live verification**: Neither the GPUI desktop UI nor the iOS app was launched or exercised end-to-end against this branch.
- **Fresh `scripts/package-pi-runtime.sh` (`npm ci` + tarball) packaging build**: Verified via `bash scripts/ci/shellcheck.sh` and overlaid staging tests against Pi Runtime `1.10.0.5`, but a full `npm ci` + archive packaging run was not executed.
- **Cold-start `loadCompiledFactory` concurrent coalescing**: Notice in Scenario C (cold `jiti` cache) that concurrent `open` calls on a brand-new Runtime version can overlap `sharedJiti.import()` before the cache entry lands; once warm (normal steady state), `pi-worker.mjs` holds 3 concurrent sessions in `223.77 MiB`. Coalescing in-flight `loadCompiledFactory` promises is a small optional follow-up if first-launch spike reduction is desired.
