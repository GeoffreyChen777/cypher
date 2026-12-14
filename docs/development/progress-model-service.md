# Progress readings from one background model process

Branch `cypher/progress-model-service`, from `origin/main` @ `9888cc02`. Commit only: nothing
pushed, no PR, no tag. Written 2026-12-11.

Owner's decision: do option 1 (one long-lived background model process for progress readings),
and option 3 (progress readings use the existing automatic-title model setting, with the
setting's description reworded). Option 2 (progress from a live plan, without a model) was not
done.

Design summary: [Runtimes §15.18](../design/runtimes.md#1518-the-background-model-service-of-helper-completions-2026-12-11).

## 1. Measurements, before and after

No real provider and none of the owner's credentials were used. A local OpenAI-compatible
endpoint (a small Python server in my scratch folder) answered every chat completion after a
fixed **0.5 s** "model time" and logged each request's arrival, finish, tool count and
system-prompt size. Pi was pointed at it through `models.json` (provider `fake`, models
`fake-large` and `fake-mini`). The Runtime was a staged 1.5.2.8 package (an APFS clone of
`cypher-agy-round-4`'s package dir) with this branch's `pi-runtime/` files copied over it. Its
npm dependency pins are identical to main's.

### 1a. Engine level, before = `origin/main` code, after = this branch (the measurement of record)

`crates/engine/examples/progress_reading_bench.rs` builds the production registry
(`default_registry_with_bridge_and_runtime` over the staged Runtime). It warms the Pi harness's
model discovery, as a long-lived engine has, then asks for 8 readings in a row through the same
function the run loop calls (`progress::ask`). The run model is `fake/fake-large`, so the default
rule picks `fake/fake-mini`. A `ps` sampler ran every 0.2 s. "Startup" is the time from the call
until the request reached the endpoint; "model" is the endpoint's own time.

| | before (`origin/main`) | after (this branch) |
|---|---|---|
| Runtime processes for 8 readings | **9** `pi` processes: 1 discovery + **1 per reading** | 1 discovery `pi` + **1** `model-service.mjs` for all 8 |
| startup per reading | 1.266 – 1.513 s (all 8) | 1st (service start): 1.029 s; then 0.002 – 0.005 s |
| model time | 0.504 – 0.508 s | 0.502 – 0.510 s |
| total per reading | 1.778 – 2.027 s | 1st 1.545 s, then 0.507 – 0.516 s |
| what each request carried | 13 tools, 8,867-char system prompt | no tools, no system prompt |

Before, each reading was a full Pi agent. That costs about 1.3 s of startup and also tokens: a
real model would bill the 13 tool schemas and ~9K characters of system prompt on every reading.

### 1b. Live turn on a private dev instance (`progress-svc`)

This used a dev instance of this branch (Pi harness, the staged Runtime, the same fake endpoint).
One Pi turn of 7 slow tool-call rounds took about 3 minutes, so four readings fired. The engine
was driven over `rpc_probe`, with `ps` sampled every 0.5 s.

"Before" here is **the same new build on a Runtime without `model-service.mjs`**: the engine then
falls back to the old one-shot path. I did not run a second, `origin/main`, build live. Section 1a
is the measurement against real `origin/main` code. This run also confirms the
new-desktop-with-old-Runtime fallback.

| | before (Runtime without the service) | after (Runtime with the service) | after, title model set to `fake/fake-large` |
|---|---|---|---|
| turn | 177 s | 180 s | 180 s |
| reading requests reached the model at | 61.2, 96.2, 131.2, 162.0 s | 60.1, 90.1, 120.2, 150.2 s | 60.2, 90.2, 120.3, 155.2 s |
| processes started for readings | 4 `pi` (one per reading, each seen ~1.0 s before its request) | 0 new (the one service process) | 0 new (same service process) |
| title | its own `pi` one-shot (13 tools) | from the service (no tools) | from the service |
| model the readings ran on | `fake-mini` (default rule) | `fake-mini` (default rule) | **`fake-large`** (the setting) |
| reading request size | 13 tools, 8,883-char system prompt | no tools, no system prompt | same |

The service's cold start in the live run took about 2.5 s: the process was first seen at 6.7 s
and the title request arrived at 9.2 s, on the loaded Mac mini. That cost is paid once per
process (every 10 idle minutes at most), not once per reading. After `dev-instance.sh stop all`
no `pi` or `model-service.mjs` process was left.

### 1c. Not measured

- **Claude subscription (`claude-bridge/`)**: not measured. I did not use the owner's Claude
  login. See section 3.

## 2. Design

### Runtime: `pi-runtime/model-service.mjs`

- `node <runtime>/model-service.mjs`, no arguments. Environment: `PI_CODING_AGENT_DIR`,
  `PI_PACKAGE_DIR`. Shipped beside `provider-service.mjs` by `scripts/package-pi-runtime.sh`.
- On the first request it builds Pi's model runtime once and keeps it:
  `claude-driver/models.ts` `piModelRegistry`, reading `auth.json`, `models.json`,
  `models-store.json` and only the provider registrations of the bundled provider packages. A
  failed build is retried by the next request. There is no agent loop, no tools or hooks, and no
  session files.
- Protocol, one JSON object per line. In: `{"id","model":"provider/model","system","prompt",
  "reasoning":"minimal"|null,"maxTokens"?,"timeoutMs"?}`. Out: `{"id","ok":true,"text"}` or
  `{"id","ok":false,"error"}`. Many requests can be in flight; answers go out as they finish.
  Bounds: 4 MB per line, 8192 max tokens, 300 s timeout.
- `reasoning: "minimal"` gives the least thinking the model has, like the old `--thinking
  minimal`. Null leaves the model's default; the two summaries use that, as before.
- Secrets: requests carry no credentials (the service reads the agent dir itself). Errors are
  generic: a provider's error text is never passed on, and a test checks that a key inside it
  does not leak. Every `console.*` of the loaded packages is silenced. The staged test checks
  that the provider key never appears on stdout or stderr.
- It exits as soon as stdin closes: the engine dropped it, stopped, or crashed.

### Engine: `crates/engine/src/session/model_service.rs`

- **Where it is created:** `registry::default_registry_with_bridge_and_runtime` →
  `ModelService::for_runtime(paths)`, held by `HarnessRegistry` (`model_service()`).
- **Spawn:** lazily, by the first request: `<current>/bin/node <current>/model-service.mjs`,
  cwd = the Runtime root (not a chat's folder), the agent context's `CYPHER_*` variables
  removed, its own process group (`process_group(0)`), `kill_on_drop(true)`. The launcher
  checks for the file at every start, so a Runtime installed later is picked up. With no
  file the service is `Unavailable` and the caller runs the old one-shot path.
- **Concurrency:** request ids come from an atomic counter. A pending map of oneshot senders
  is filled by one stdout reader task. The stdin write is serialised by a tokio mutex; the
  wait is not.
- **Crash/restart:** when stdout ends, the reader marks the process ended and drops every
  pending sender, so all waiting requests fail with `Ended` and none hangs. The next request
  sees the process is not alive (`ended` flag or `try_wait`) and starts a new one. A broken
  pipe on write does the same.
- **Timeout:** per request (45 s for readings, as before; 60 s per title attempt; 45 s / 180 s
  for the two summaries, as before). A timed-out request is removed from the map; its late
  answer is ignored and the process stays up.
- **Idle shutdown:** a watcher per process (holding only a `Weak` to the service) stops it
  after 10 minutes with nothing in flight. It re-checks no sooner than a quarter of the idle
  time, so a long request never makes it spin. The next request starts it again.
- **Kill:** dropping the process kills its group with `killpg(SIGKILL)` and `start_kill`.
  Dropping the registry drops the service. If the engine itself dies, the service sees stdin
  close and exits.
- Stderr lines are logged at `debug`, cut to 300 characters.

### Routing: `crates/engine/src/session/helper_model.rs`

`service_model(harness, model)` decides what the service serves:

- a Pi `provider/model` → as is;
- `claude-bridge/<id>`, or a bare Claude Code id on the Claude runtime → `claude-bridge/<id>`;
- anything else → `None`. That covers no model (the harness default), the mock harness, and a
  Claude chat with a non-Claude model id.

`helper_model::complete` uses the service when `service_model` gives a model and a service
exists. On `Unavailable` it falls back to the old `titles::collect_text` one-shot run. Any other
service error is returned, and the caller skips silently with tracing.

### Which one-shot users moved

| User | Moved? |
|---|---|
| Progress readings (`session/progress.rs` `ask`) | **yes** |
| Automatic titles (`session/titles.rs`) | **yes** (retry ladder kept) |
| Context recovery's summary (`session/context_recovery.rs` `ask_model`) | **yes** (reasoning left at the model default, as before; its "did not answer within Ns" wording kept) |
| The handoff summary (`session/native.rs` `RecoveryModelSummarizer`) | **yes** |

All four were the same pattern (`one_shot_route` + `collect_text`), so moving them was
trivial. Nothing was left behind. Pi's own in-process helpers (translation, the permission
judge) already run inside the agent process and were out of scope.

## 3. Claude subscription and Antigravity

**Claude subscription (`claude-bridge/`).** Before, a reading or title on a Claude model was a
one-shot run of the Claude runtime: a `claude-driver` Node process, its full startup (tool
module, MCP config, model registry for translation), then the Agent SDK's `query()`, which
starts a Claude Code CLI process. Now the service runs the same SDK one-off `query()` the
permission judge and the translation already use (`features/claude-one-off.ts` `sdkStream`):
no tools, `settingSources: []`, `persistSession: false`, thinking disabled, private working
dir, connectors off. That removes the driver process. The SDK still starts one Claude Code
process per query; that part cannot be removed on a compliant path. Nothing uses the OAuth
token against the API.

I did not choose one persistent streaming-input SDK session for many readings. A session is one
conversation: every reading would carry all earlier readings (and titles) as context, so tokens
grow with each one and readings of different chats would leak into each other. Rotating
sessions just to bound that would rebuild the cost this removes. **Not measured** (no Claude
login was used). The process saving is inferred from the code: one fewer Node driver process
per Claude reading. The routing is covered by tests.

**Antigravity (agy).** There is no agy runtime on `origin/main` (no `HarnessId`, no
`pi-runtime/agy-driver/`), so this branch could not route agy runs at all. Once agy lands, its
runs fall into `service_model`'s `_ => None` arm, and `helper_model::complete` would then make a
one-shot run **on the agy harness**. **That has to change when the agy branch merges:** a reading
or title of an agy run must use the title model setting (served by the service), else a non-agy
default, else skip — never an agy request.

## 4. The setting's wording

Desktop only; iOS has no title model setting. Label unchanged ("Automatic titles"):

- row description: "Model used for new session titles" → **"Names new sessions and estimates
  progress on long turns"**
- standalone page subtitle: "Choose the model used for new session titles." → **"Choose the
  model that names new sessions and estimates progress on long turns."**
- save notice: "Saved on X. Applies to new title generations." → **"Saved on X. Applies to new
  titles and progress estimates."**

Screenshot (Settings → Agents, dev instance `progress-svc`):
`/Users/administrator/.cypher-development/local-ui-progress-svc/capture/settings5.png`.

With the setting unset, readings keep today's default (`progress::pick_model`): the run
provider's first small-tier model (haiku/mini/nano/flash/small/lite, not "compact"/"internal"),
else the run's own model. For a run on `fake/fake-large` it picked `fake/fake-mini`. On a
Claude chat it picks the first small-tier Claude Code id in the Claude runtime's catalogue
(a Haiku), now served as `claude-bridge/<id>` by the service.

## 5. Commits

| sha | subject |
|---|---|
| `51f78430` | Runtime: a background model service for the engine's helper completions |
| `9e1b1c8a` | Engine: helper completions from one background model process |
| `c78c483e` | Settings: the title model also estimates progress on long turns |
| (this commit) | docs: the background model service — design section and report |

## 6. Tests and gates

Run on this machine at the commits above.

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test -p cypher-engine --lib` | **545 passed, 0 failed**, 2 ignored |
| `cargo test -p cypher-engine --test it` | sandbox: 429 passed, 6 failed, 5 ignored. The 6 are the known pty/FSEvents sandbox-only tests (`repos_diffs_terminals` ×5, `device_routing::terminal_stream_proxies_over_the_relay`). Rerun outside the sandbox: `repos_diffs_terminals` + `device_routing`, **33 passed, 0 failed**. Total **435 passed, 0 failed** |
| `cargo test -p cypher-ui --lib` | **1361 passed, 0 failed**, 1 ignored |
| `npm --prefix pi-runtime test` | **652 passed, 0 failed** (incl. the new `model-service.test.mjs`, 8) |
| `npm --prefix pi-runtime run test:staged` (staged Runtime above) | 41 passed, 1 failed in the sandbox: `cypher-permissions.staged` (`EPERM mkdtemp ~/.cypher-permissions-e2e-*`, sandbox only). Rerun outside the sandbox: **17/17**. New `model-service.staged.test.mjs`: **1/1** |
| iOS | not run: iOS did not change |
| `scripts/package-pi-runtime.sh` | **not run**, as the brief says. The new copy line and the two new test invocations in it have not been executed by the package script itself |

New tests:

- **Engine, against the Runtime's real protocol code with a fake model runtime**
  (`model_service::fake`, Node):
  - 12 requests in flight at once, answered out of order to the right callers, plus 5 more,
    all from **one** process (`starts() == 1`, and the fake's own start log shows 1);
  - a crash fails both in-flight requests, and the next request starts a new process;
  - the process stops after its idle time (a request in flight keeps it up past that), and the
    next request starts it again;
  - dropping the service kills the process;
  - with no Runtime file it is unavailable and starts nothing;
  - a request past its timeout is given up without ending the process;
  - answer parsing.
- **Routing table** (`helper_model`).
- **Progress:** readings run on the title model (Pi and `claude-bridge/`) from one service
  process, with no harness run; with no title model the default pick (`fake/mini`) is used;
  a Runtime without the service falls back to one one-shot run.
- **Titles:** a served title model answers from the service (no harness run, one process). The
  existing title tests still pass through the fallback path.
- **Runtime unit:** request checks and bounds, one registry build for many requests, minimal
  reasoning only when asked and only for reasoning models, out-of-order answers by id,
  `claude-bridge` only through the SDK, generic errors (no key leak), a failed build retried,
  timeout, line splitting across chunks and the end of stdin.
- **Runtime staged:** the real Pi model runtime of the stage against a local endpoint: 3
  concurrent + 2 sequential requests, `tools` absent, the key sent as the bearer and never
  printed, exit 0 on stdin close.

**Verified:** everything in the tables above; the live process counts and the setting
taking effect (section 1b); no leftover processes after the instance stopped.

**Inferred, not verified:** the Claude-subscription path's savings (no login used); behaviour
against real providers (only the fake endpoint and fakes were used); `package-pi-runtime.sh`
packaging the file (not run); Linux (only macOS ran).

## 7. Releases and version coupling

- **Runtime release needed**: it must ship `model-service.mjs`. `pi-runtime/release.json` on
  main says 1.5.2.7; this branch does not bump it, and the agy branches already use 1.5.2.8, so
  the version needs coordinating at release time. `scripts/ci/release.py` does not require the
  file in the archive. That is deliberate: the engine treats it as optional.
- **Desktop release needed**: the engine routing and the reworded setting.
- **No min-version coupling** either way. New desktop + old Runtime → `Unavailable` → the old
  one-shot path (seen live, section 1b "before"). Old desktop + new Runtime → the file is
  unused. `minimumCypherVersion` does not need to change.
- **iOS**: nothing.

## 8. What the brief got wrong

1. **`pi-runtime/agy-driver/runtime.ts` does not exist on this base**, and neither does any
   Antigravity runtime: `origin/main` @ `9888cc02` has no agy `HarnessId` and no agy driver.
   "An agy chat presumably an `agy acp`" and the agy routing instruction cannot apply here
   (see section 3 for what must happen when agy merges).
2. **"Today's default rule (the same one titles use)" is false.** Titles and readings had
   different defaults. Titles: `titles::cheapest_model`, the first small-tier model of **any**
   provider in the run harness's catalogue, else the **last** model, and on the last retry the
   harness default. Readings: `progress::pick_model`, a small-tier model of **the run's own
   provider**, else the **run's own model**, which may be a large one. I kept each one's own
   default when the setting is unset; only the setting is shared.
3. **The claude-driver's permission judge does not call `piModelRegistry(...).stream` for Pi
   providers.** `claude-driver/runtime.ts` `judge` is an Agent SDK `query()` only.
   `piModelRegistry` is used by the Claude driver's **translation**
   (`claude-driver/models.ts` → `translationModels`). Pi's own judge goes through
   `ctx.modelRegistry` inside the Pi extension.
4. Not stated in the brief, found in the code: **automatic titles had no timeout at all**
   (`collect_text` unbounded). Each attempt is now bounded at 60 s.
5. The brief's other descriptions held: a Pi reading spawns a whole Pi agent (measured: 13
   tools, ~8.9K-character system prompt, ~1.3 s startup), the timings `FIRST_AFTER`/`EVERY`/
   `CHECK_EVERY`/45 s, the setting's storage and RPCs, `one_shot_route`, and iOS (it has no
   such setting).

## 9. Leftovers

- Dev instance `progress-svc`: stopped (`stop all`). Data:
  `~/.cypher-development/local-engine-progress-svc`, `~/.cypher-development/local-ui-progress-svc`
  (holds the screenshot). No launchd job was created.
- Fake endpoints: stopped.
- Staged Runtime clones `target/pmstage/{rt,rt-old}` and the bench agent dir live inside this
  worktree's `target/`.
