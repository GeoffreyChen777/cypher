# agy round 8

## Step 1 — helper model rule, slash menu, merge

Branch `cypher/agy-round-8` (from `cypher/agy-round-7` @ `795b8987`), commit only. Ran 2026-12-13, 16:58 UTC onwards, on the
Mac mini. Model answering: `PI_MODEL=claude-opus-5-5`. No dev instance, no live agy run (step 2 does the live check).

### A. Merge of origin/main

`git fetch origin`: `origin/main` is still `585199ac`, and it is **already an ancestor** of this branch (round 6 merged it). The
merge is a **no-op**: no merge commit.

### B. Helper model = smallest matching model of the chat's own provider, else the chat's model

Owner decision 2026-12-13. Automatic titles and progress readings now pick their model with **one table-driven rule for every
runtime** (`crates/engine/src/session/helper_model.rs` `pick` / `pick_for`):

1. a title model set in Settings → Titles wins (routed as before with `one_shot_route`: `claude-bridge/…` on the Claude
   runtime, any other on Pi);
2. else the **smallest model of the chat's current provider** that the table matches in that runtime's own model list;
3. else the **chat's current model** (none named: the runtime's default). A title's last retry also takes the chat's own
   model (before, it took the harness default).

The table is the new shared vector **`protocol/vectors/helper-model-v1.json`** (`exclude`, `providers`, 14 `cases`). The
engine's const table (`HELPER_PROVIDERS`, `HELPER_EXCLUDE`) is pinned to it. Each row lists provider ids and its small-model
patterns in order of preference:

| provider ids | patterns (preference order) |
|---|---|
| `claude-bridge` (the Claude runtime's subscription), `anthropic` | `haiku` |
| `openai`, `openai-codex` (ChatGPT), `azure-openai-responses` | `mini`, `nano` |
| `google`, `google-gemini-cli`, `google-vertex` | `flash lite`, `flash` |
| `antigravity` (agy's own catalogue) | `hydrogen` |
| `*` (every other provider: NewAPI gateways, Devin, …) | `haiku`, `mini`, `nano`, `flash lite`, `flash`, `hydrogen`, `lite`, `small` |

- The chat's provider: the Claude runtime is `claude-bridge` (its whole catalogue), agy is `antigravity` (its whole catalogue),
  and a Pi chat is the `provider/` of its model id, matched only against that provider's own `provider/…` rows. No ids are
  hard-coded per case; patterns are matched against the provider's actual model list.
- Matching is by **whole name tokens** (lowercase letter/digit runs, contiguous): `mini` matches `gpt-6-mini`, not `gemini`.
  The old heuristic (`titles::is_callable_small_tier`, a substring test) matched "mini" inside every **gemini** id. It is gone,
  together with `titles::cheapest_model` and `progress::pick_model`. `compact`/`internal` variants are never picked.
- "Smallest" = the row's pattern order; within a pattern, catalogue order. OpenAI is `mini` before `nano` (my choice: mini is
  OpenAI's general small tier, nano its classification tier. Progress readings need a parseable JSON answer).
- **agy:** the pick (Gemini 4 Hydrogen) runs on **unmodified agy itself**, as a one-shot run of the agy harness. That is the
  driver's ACP session with agy, the supported interface of Antigravity Additional Terms cl. 6 (`docs/design/runtimes.md`
  §16). It never goes through the background model service, which can't serve agy anyway. `crates/harness/src/agy.rs`
  `start_config`: a one-shot run is **held to no tools** (`tools: []`, so the driver's hook denies every call, through
  `policy-host.ts` `agyProfileAllows`). It also gets **no MCP servers**, and `persistSession: false` as before. The output is a
  title or a progress line for Cypher's own page; nothing streams agy's output into another agent's loop. No agy credential is
  named (`agy_never_names_credentials` passes).
- **Removed** (round 7 A13): the agy → smallest-Claude-model fallback (`smallest_claude_model`), `helper_harness` (agy → Pi's
  catalogue), `AGY_UNSERVED` / `is_agy_unserved`, and the engine's `agy_unserved` flag (`title_settings.rs`). The proto
  field `TitleModelSettings::agy_unserved` stays on the wire for older desktops; it is never set now.
- **Context recovery and handoff summaries are unchanged.** They have no "unset" case: they run only on the explicit
  recovery model (Settings → Context recovery), routed by `one_shot_route`, which never routes to agy.
- Docs: `docs/design/runtimes.md` §15.18 (Model, Antigravity runs) rewritten.

**Desktop Settings → Titles** (`crates/ui/src/settings/titles.rs` `automatic_model_hint`): while no title model is chosen, the
row says, in neutral ink (`text_muted`, 11 px, under the description):

> If you don't choose one, each chat uses a small model from its own provider, or its own model.

It is hidden once a model is chosen. Round 7's agy hint and `agy_unserved_hint` are removed. The pinning test is now
`the_row_says_what_names_a_chat_without_a_title_model`: it pins the whole sentence, checks that a chosen model hides it, and
checks that an older host's `agyUnserved: true` is ignored. iOS has no such setting and no change.

| test | where | what |
|---|---|---|
| `the_helper_table_matches_the_vector` | `helper_model.rs` | engine table == vector (`exclude`, every row, `*` last) |
| `helper_model_vectors` | `helper_model.rs` | all 14 vector cases through `pick`: Claude (Haiku; no Haiku → own model), Pi on OpenAI (mini before nano, other providers' rows ignored, `compact` never), ChatGPT subscription with nothing small → own model, Anthropic API, Google (Flash-Lite; `gemini` ≠ `mini`), a NewAPI gateway (`*` row), Devin → own model, Pi default → none, agy → Hydrogen, agy without Hydrogen → own model, and a set title model wins on Claude, agy and Pi |
| `a_runtime_without_a_provider_keeps_the_chats_model` | `helper_model.rs` | mock runtime; a blank title model counts as unset |
| `titles_use_the_chats_provider_small_model_else_its_own` | `titles.rs` | end to end through `TitleGenerator` with the fake service: Pi OpenAI → `openai/gpt-6-mini`, Pi Anthropic → Haiku, Devin → own, Claude → `claude-bridge/claude-haiku-5-5` (all from the service, no one-shot); agy → **one-shot run on the agy harness, model `gemini-4-hydrogen`, read-only, never the service**; then a set title model wins on agy, Claude and Pi (no agy run) |
| `an_agy_runs_reading_runs_on_hydrogen_on_agy_unless_a_title_model_is_set` | `progress.rs` | a progress reading of an agy run: one-shot on agy with Hydrogen, service not started; with a title model: the service, no agy run |
| `explicit_title_model_is_pinned_for_every_retry` | `titles.rs` | pinned model on every retry; the automatic pick's last retry → the chat's own model |
| `the_model_is_a_small_one_from_the_runs_provider` | `progress.rs` | old cases through the new rule (provider-scoped, compact skipped, no match → own model) |
| `a_one_shot_helper_run_is_held_to_no_tools` | `crates/harness/tests/agy.rs` | an agy one-shot start frame: `tools: []`, `mcpServers: {}`, `persistSession: false`, model `gemini-4-hydrogen` |
| `the_row_says_what_names_a_chat_without_a_title_model` | `crates/ui/src/settings/titles.rs` | the Titles sentence (replaces `the_row_says_when_agy_titles_find_no_model`) |

Commit: `34afb98e`.

### C. Slash menu: hide unrunnable commands on every runtime

Round 7 (A18) introduced `Run::Absent` (hidden) beside `Run::Unavailable` (greyed), but used it only in the agy column. On
Claude, `/export-html` and `/subagent-config` were still **`Run::Unavailable`**, so they showed greyed. They are now `Run::Absent`
(`crates/engine/src/commands/table.rs`). One rule holds on every runtime: **`Absent` (never runs here) is hidden and not found
by typing; `Unavailable` is only for a command still to come, greyed with its reason.** A command typed in full is still answered
with the reason. Remaining greyed rows: agy `/explain`, `/scripts` ("Not on Antigravity chats yet"), plus the dynamic ones (`/goal`
"Needs a newer Pi Runtime", `/topic` outside a workspace chat, a Pi row its Pi doesn't list).

The vector `protocol/vectors/commands-v1.json` changes as follows. The table's Claude cells for both commands get `menu: false`,
and the "table, Claude" listing reply drops both rows. The two render cases that showed them greyed become "left out" cases:
the desktop `export` query now finds nothing, and the iOS `sub` query lists no `/subagent-config`. The `about` text is updated.
`docs/design/commands.md` §2.1/§2.2 say the same.

| test | side |
|---|---|
| `every_runtime_hides_what_it_never_runs` (`crates/engine/src/commands.rs`) | engine: for Pi, Claude, agy, every `Absent` row is missing from the listing, every `Unavailable` row is listed with its reason, and Claude's two are `Absent` and still answered when typed |
| `commands_table_render_vectors` / `table_matches_the_vector` (engine `it` `commands_table.rs`) | engine `it`: the table and listings equal the vector |
| `commands_a_runtime_never_runs_are_hidden_on_every_runtime` (`crates/ui/src/composer/slash_menu.rs`) | desktop: over the vector, every `menu: false` cell is not listed and not found by typing on its runtime; every other class-3 row is greyed (5 hidden cells: agy 3, Claude 2) |
| `testCommandsARuntimeNeverRunsAreHiddenOnEveryRuntime` (`apps/ios/CypherTests/Composer/CommandsTableTests.swift`) | iOS: the same rule over the same vector |
| desktop + iOS render vectors | both clients' existing per-platform render cases (updated) |

Commit: `d8ed1f01`.

### Kept as decided

These are untouched: the consent-folder probe, media libraries never walked, `code_search` following the web-search setting,
and only `free-tier` counting as free.

### Gates

Code head `9a7542f0`. The report commit after it changes only this file.

| gate | result |
|---|---|
| `env -i HOME=$HOME PATH=<csa2 node-v24.24.0>/bin:/usr/bin:/bin:/usr/sbin:/opt/homebrew/bin npm --prefix pi-runtime test` (no install; `node_modules` cloned from agy-round-7, lock `cmp`-equal), in the tool sandbox | **854 tests: 853 pass, 0 fail, 1 skipped** (`pi-runtime/` unchanged by this step) |
| staged suites, all 19 `*.staged.test.mjs` files against `target/agy8/stage` (round 7's stage cloned, every source `cmp`-equal to HEAD), `--test-timeout=120000` and an outer 300 s `perl alarm` each | **70/70**. 15 files pass in the tool sandbox. The 4 that need Seatbelt nesting or local listeners (`claude-driver/models`, `agy-driver/bash`, `extensions/cypher-permissions`, `extensions/cypher-permissions-proxy`: 2+4+18+1) pass **outside** it (`target/agy8/staged.sh`, approved) |
| staged sandbox hang (my error, recorded) | my first in-sandbox loop gave the stage as a **relative** path. `model-service.staged.test.mjs` then hung for 39 min (the orchestrator found pids 76738/76741; they had already ended when I ran `kill`). `--test-timeout` did not end it. Rerun with the absolute stage path and an outer alarm: 1/1 in 3 s. **The outer alarm does not end the test's child process.** The in-sandbox `cypher-permissions-proxy` run hit the alarm, and its child (pid 14642, `--test-isolation=process`) was still running at 18:34 UTC. I stopped it then. It was alive during both `cypher-update` failures below, so it may have caused them (a hung proxy test on loopback); not proven |
| `cargo fmt --all --check` | clean |
| CI headless test stage (`cargo test --locked --no-default-features <HEADLESS> --features cypher-sync/mock-server`), outside the sandbox (openpty) at `34afb98e` | **every binary green except `cypher-update`**: engine lib 571/0 (2 ignored), engine `it` **453/0** (5 ignored), engine `commands_table` 3/0, harness `agy` 17/0, proto/doc/rpc/e2e/sync/net/… all ok. `cypher-update` lib failed 2/27 in that run and 6/27 in a `--no-fail-fast` rerun of the crates after it. Each failure is a 3 s `Elapsed` or `tcp connect error … Operation timed out (os error 60)` to its own `127.0.0.1` test server. **Alone on an idle machine: 27/27.** The crate is untouched by this step. I did not establish why loopback connects timed out (the first run overlapped my staged suites; the second did not). Not retried away: it is listed as open |
| `9a7542f0` vs the tested `34afb98e` | one import moved into `progress.rs`'s test module (headless clippy). Re-tested after it: both clippy gates. The engine tests were not rerun (no code path changed) |
| CI headless clippy (`cargo clippy --locked --no-default-features <HEADLESS> --all-targets -- -D warnings`) | clean at `9a7542f0` (it caught the unused import at `34afb98e`) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean at `9a7542f0` |
| `cargo test -p cypher-ui --lib --locked` | **1399 passed, 0 failed, 1 ignored** |
| `cargo test -p cypher-engine --lib -- helper_model titles progress commands` | 35/35 (before the final import move) |
| `xcrun swift-format lint --strict -r apps/ios/Cypher apps/ios/CypherTests` | clean |
| iOS CypherTests, full (`-scheme Cypher -only-testing:CypherTests`, Xcode 27.2, own simulator `agy8s1` `78AEBB39-BCB0-4526-BF55-63DB00B18518`, iOS 27.2) | **950 tests, 6 skipped, 0 failures** (152 s). Round 7 had 949; +1 is `testCommandsARuntimeNeverRunsAreHiddenOnEveryRuntime`. Simulator deleted afterwards |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

### Where this brief was wrong (unsoftened)

- **"on Claude chats this hides `/export-html` and `/subagent-config` (Run::Absent)"**: on Claude they were **not** `Run::Absent`.
  They were `Run::Unavailable` and shown greyed. `Absent` existed only in the agy column. Hiding them took changing the table
  cells, not applying an existing rule.
- **"merge origin/main (currently 585199ac)… may be a no-op"**: it is a no-op, so there is no merge commit to report.
- **"everything it runs (titles, progress readings, context recovery, handoff summaries)"**: context recovery and handoff
  summaries never had an unset case. They run only on the explicit recovery model, so rule 2/3 cannot apply to them. They are
  unchanged.
- **"agy → its smallest model … through the service"** is impossible as phrased. The background service serves only Pi and
  Claude-subscription models, never agy's. An agy helper is therefore a **whole agy session per call** (one per title attempt,
  one per progress reading during a long turn), on the owner's agy quota. That is the cost round 7 had avoided on purpose (it
  previously said "a whole agy session, on the owner's agy quota, per reading"). It is compliant, but it is the most expensive
  helper path. See open question 1.
- **"staged suites (as round 7 ran them)"**: round 7 did **not** run most staged suites ("other staged suites not run"). The
  scripts referred to are round 6's.
- **Brief's npm gate PATH**: with `/usr/sbin` and Homebrew on it, the whole suite passes **inside** the tool sandbox (854/853/0/1).
  Round 7's 3 sandbox failures were the missing `/usr/sbin/lsof`, as round 7 suspected.

### Open questions for the owner ("ask me" mode; defaults applied)

1. **Progress readings on agy cost one agy session each.** With no title model, a long agy turn starts a short Hydrogen
   session for every reading (in-flight-guarded, so at most one at a time), on the agy quota. Options:
   (a) keep it (the decision as given; **applied**);
   (b) agy readings only when a title model is set, while titles still use Hydrogen;
   (c) cap agy readings per turn.
   My recommendation: **(b)** if step 2's live check shows the per-reading session start is slow (seconds) or eats quota
   visibly; otherwise (a).
2. **OpenAI's preference order** `mini` before `nano` (applied). Change it in the vector if you want the literal smallest.

### What step 2 must check live

- **agy title from Hydrogen via agy**: a new agy chat (no title model) gets a generated title. The driver log shows a one-shot
  start with `model: gemini-4-hydrogen`, `tools: []`, `persistSession: false`, and no permission card. Note how long the
  session start takes, and the quota effect.
- **agy progress reading**: a long agy turn shows readings. Count the extra agy sessions.
- **Claude small model**: a Claude chat titled through the service with `claude-bridge/<haiku>`.
- **Pi provider small model**: a Pi chat on a provider with a small model (e.g. OpenAI → `…-mini`) and on a NewAPI gateway.
- **No-match fallback**: a Pi chat on a provider with no small model (e.g. the ChatGPT subscription without mini, Devin)
  titled by its own model.
- **Set title model wins**: set one in Settings → Titles; agy, Claude and Pi chats all use it (no agy session for titles).
- **Settings → Titles**: the new sentence while unset, gone once set (desktop only).
- **Slash menu**: Claude chat, where `/export-html` and `/subagent-config` are absent, typing `export` finds nothing, and typed
  `/export-html x` answers "Export runs in Pi chats only". agy chat, where `/fast`, `/export-html`, `/subagent-config` are absent
  and `/explain`, `/scripts` are greyed. Pi chat, where all are present. Both desktop and iPhone.

### Leftovers

- `target/agy8/` scratch: logs, `stage/` (APFS clone of round 7's stage, every source `cmp`-equal to this head's
  `pi-runtime/`, which this step did not change), `staged.sh` / `overlay-stage.sh`, `scratch/`.
- `pi-runtime/node_modules`: a `cp -c -R` of agy-round-7's (lock `cmp`-equal), untracked.
- Simulator `agy8s1` `78AEBB39-BCB0-4526-BF55-63DB00B18518`: **deleted**.
- `target/ios-unit-tests/` (derived data), `target/debug/` (this worktree's cargo target).
- Open: the `cypher-update` loopback-connect timeouts under load (see Gates). It is untouched by this step, and its cause is
  not found.

### End state

Nothing pushed, no PR, no tag, no version bump. No dev instance was started; the owner's instances were not touched. No
`cargo`, `xcodebuild` or node process of this step is left running. Commits: `d8ed1f01` (C), `34afb98e` (B), `9a7542f0`
(clippy import), plus this report.

## Step 2 — live re-check, final gates

Ran 2026-12-13, 18:37–19:30 UTC, on the Mac mini. Model answering: `PI_MODEL=claude-opus-5-5`. Base `924b4b31`. Step 2's
commits: `a5130bbf` (helper-completion log line), `71e4fca1` (a chat is not titled twice at once), plus this report.

### Rig

- Instance **`agy-round8`**, **local mode** (no Edge: round 7's local Edge on `127.0.0.1:27691` was not running, see the
  `cypher-update` section), fresh engine dir `~/.cypher-development/local-engine-agy-round8`. Started only by launchd: one-shot job
  `dev.cypher.agy-round8` (`target/agy-round8/dev.cypher.agy-round8.plist`: ProcessType Interactive, RunAtLoad, no KeepAlive,
  AbandonProcessGroup, clean PATH with a no-op `cargo` shim; the app is built by `target/agy-round8/build-app.sh`). Restarted once
  (stop all, bootout, bootstrap) after the title fix.
- Runtime stage `target/agy8/stage`: `pi-runtime/` is unchanged since round 7's head, and my own loop `cmp`-checked all 100 staged
  source files against this head (0 differ; lock equal).
- Permission control on, every approval "Ask me" (`target/agy-round8/setup.sh perms-on`, `ask`). agy 1.5.25, plugin 1.0.2, signed in,
  tier "Google AI Ultra" (Settings → Agents shows "Signed in · Google AI Ultra"). The Claude runtime is signed in on this Mac.
- Pi on this fresh instance has only the `claude-bridge` provider, and **a Pi chat on `claude-bridge/…` runs on the native Claude
  runtime** (engine log: `chat runs on the native Claude runtime chat=pi-t1`). So no live Pi-provider case exists here.
- Driving: `target/agy-round8/chat.py` (create/run chats over `rpc_probe` on this instance's engine only) and `drive.sh` (dev-capture
  clicks and captures). Screenshots cited below are in `docs/development/agy-round-8/` (downscaled).
- iPhone leg: **not done.** Round 7's local Edge was down, and starting one would have needed a new rig plus approvals. iOS is covered
  by the full CypherTests run below.

### Seen live vs only tested

| check | result | how seen |
|---|---|---|
| (a) agy title, no title model | **seen.** "Explain Calc Script Functionality" from Gemini 4 Hydrogen, run as a one-shot on agy | engine log `helper completion harness=Antigravity model="gemini-4-hydrogen" via="one-shot" ms=26360`, driver log `policy: start chat=- level=read-only`, no hook line and no card for `chat=-`; [r8-s02-agy-title.png](agy-round-8/r8-s02-agy-title.png) |
| (a) its timing | first title on the fresh engine dir **26.4 s**, of which **22.5 s was Pi's ripgrep download** (see finding R8-3). Later agy titles took **5.1 s** (agy session started 2.7 s after the send) | engine and driver logs |
| (a) Claude chat title | **seen.** `claude-haiku-5-5` via the background service, 5.0 s / 2.3 s ("Binary Heap Definition Explained", "Ping Response Test") | engine log; [r8-s03-titles.png](agy-round-8/r8-s03-titles.png) |
| (a) Pi chat title | only the `claude-bridge` Pi provider exists here, and it runs on the Claude runtime: Haiku via the service, 4.9 s ("Trie Data Structure Explained"). **A real Pi provider (OpenAI/NewAPI): tested only** (`titles_use_the_chats_provider_small_model_else_its_own`, `helper_model_vectors`) | engine log |
| (a) no small model → chat's own model | **tested only.** Not reproducible: every catalogue here has its small model (agy Hydrogen, Claude Haiku). Covered by `helper_model_vectors` (Devin, ChatGPT without mini, agy without Hydrogen) and `a_runtime_without_a_provider_keeps_the_chats_model` | — |
| (a) progress readings on agy | **seen** ("Running fifth command (step5) 67% · 2 steps left"). Measurement below | [r8-s04-agy-progress.png](agy-round-8/r8-s04-agy-progress.png), [r8-s05-agy-long-done.png](agy-round-8/r8-s05-agy-long-done.png) |
| (b) a set title model wins | **seen** on agy, Claude and Pi(`claude-bridge`). With `claude-bridge/claude-haiku-4-5` set, all three were titled by `claude-haiku-4-5` via the service ("Pong Response Session", "Probabilistic Set Membership Test", "Skip List Data Structure Explanation"). **No agy one-shot session started** (no `chat=-` policy start) | engine log; [r8-s13-titles-all.png](agy-round-8/r8-s13-titles-all.png) |
| (b) Settings → Titles sentence | **not seen on screen.** The "Automatic titles" row sits below the fold of Settings → Agents, and the dev-capture driver's `scroll` (wheel at several points, both signs) and PageDown/End keys did not move that page, even with the window at its 1200×1050 maximum. **Tested only** (`the_row_says_what_names_a_chat_without_a_title_model`). The instance is left running with no title model set, so the owner can scroll to it |
| (c) slash menu, agy | **seen.** `/explain` and `/scripts` greyed "Not on Antigravity chats yet". `/ex` lists only `/explain` (no `/export-html`), `/sub` has no `/subagent-config`, `/fa` → "No matching commands" | [r8-s14-slash-agy.png](agy-round-8/r8-s14-slash-agy.png), [r8-s15-agy-ex.png](agy-round-8/r8-s15-agy-ex.png), [r8-s17-agy-fa.png](agy-round-8/r8-s17-agy-fa.png) |
| (c) slash menu, Claude | **seen.** `/ex` lists only `/explain`, `/sub` has no `/subagent-config`. Typed `/export-html x` is answered "/export-html: Export runs in Pi chats only" | [r8-s18-claude-ex.png](agy-round-8/r8-s18-claude-ex.png), [r8-s19-claude-sub.png](agy-round-8/r8-s19-claude-sub.png), [r8-s20-claude-export-sent.png](agy-round-8/r8-s20-claude-export-sent.png) |
| (c) slash menu, Pi | **seen** (a Pi chat on Pi's default, menu only, never sent). `/export-html` and `/subagent-config` both listed, not greyed | [r8-s22-pi-ex.png](agy-round-8/r8-s22-pi-ex.png), [r8-s23-pi-sub.png](agy-round-8/r8-s23-pi-sub.png) |
| (c) iPhone slash menu | **tested only** (`testCommandsARuntimeNeverRunsAreHiddenOnEveryRuntime` in the full CypherTests run) | — |
| (d) A1 escalation card | **seen.** `date > ~/.cypher-development/agy8-outside-a1.txt` was blocked in the sandbox and raised "Run `date` outside the sandbox", Requested by "Antigravity · Gemini 4 Hydrogen". After Deny the file does not exist, and the header reads "Ran 1 command · 1 blocked · 1 denied" | [r8-s25-a1-card.png](agy-round-8/r8-s25-a1-card.png), [r8-s26-a1-denied.png](agy-round-8/r8-s26-a1-denied.png) |
| (d) A2 DNS in the sandbox | **seen.** `curl … https://example.com` by name in the sandbox → `200` | [r8-s26-a1-denied.png](agy-round-8/r8-s26-a1-denied.png) |
| (d) first sandboxed command, fresh engine dir | the instance's first `permissions.compile` took **2.83 s** (the ≤3 s first-index wait), and later compiles took 0.10 s. Bash then started 0.11 s after its hook | driver log (`target/agy-round8/driver.log`) |
| (d) footers | **seen.** agy "Dec 13, 6:44 PM · Gemini 4 Hydrogen", Claude "Dec 13, 6:58 PM · Claude Opus 5.5" | [r8-s15-agy-ex.png](agy-round-8/r8-s15-agy-ex.png), [r8-s18-claude-ex.png](agy-round-8/r8-s18-claude-ex.png) |
| (d) Stopped mark | **seen on agy.** `sleep 90; echo late` was stopped from the composer and ends with a neutral "Stopped" rule, footer under it. The killed command is counted "1 failed" (see R8-4) | [r8-s27-agy-stopped.png](agy-round-8/r8-s27-agy-stopped.png) |
| compliance | every agy helper ran as a one-shot ACP session of unmodified agy 1.5.25 (`level=read-only`, no tool call reached the hook, nothing persisted). Its output was a title or a reading for Cypher's own page. No token or keyring read, no AI credits, no paid model. Nothing proxy-like was seen | — |

### agy readings: the cost measurement (open question 1)

One long agy turn (six `sleep 25; echo stepN` commands, **2 m 50 s**, no title model):

| reading | agy session start (driver) | completion (engine) | total | agy session part |
|---|---|---|---|---|
| 1 | 18:45:37.10 | 18:45:47.15 | 11.4 s | 10.1 s |
| 2 | 18:46:12.04 | 18:46:15.87 | 5.2 s | 3.8 s |
| 3 | 18:46:42.17 | 18:46:45.80 | 5.1 s | 3.6 s |
| 4 | 18:47:17.25 | 18:47:20.61 | 4.9 s | 3.4 s |

- **4 extra agy sessions** for a 2 m 50 s turn: one per 30–35 s once the turn has run 60 s (`FIRST_AFTER` 60 s, `EVERY` 30 s, at most
  one in flight, skipped when nothing new happened). Each was about 5 s (the first 11 s, while agy warmed up). The readings landed on screen
  while the turn ran. Extrapolated, a 30-minute agy turn starts about 58 Hydrogen sessions.
- **Quota effect: not measurable from Cypher.** agy shows no usage counter through ACP, and reading its account is off-limits
  (cl. 6). Nothing visibly slowed or failed.
- **Recommendation for open question 1: (a), keep per-reading agy sessions.** By step 1's own test, (b) was for a slow start or
  visible quota use, and neither showed: about 1.3 s to start and about 5 s per reading. If the owner later sees Ultra quota pressure,
  (c) is the cheap follow-up: after the first 5 minutes of a turn, read every 2 minutes instead of 30 s. That is one constant in
  `progress.rs`.
- Related: the duplicate-title bug below would have doubled the title cost on short agy chats. It is fixed (`71e4fca1`).

### Found and fixed

**R8-1. A chat could be titled twice at once (`71e4fca1`).** The engine titles a chat at send time and again when its first
turn completes untitled ("the Done-time call stays as the retry"). When a turn finished before the first title landed, a second
generation started beside the first. Seen live: with the title model set, `cl-t2` and `pi-t2` each made two Haiku calls. The
send-time calls (started 18:52:01.5/01.8) took 18 s, and the Done-time calls won at 9.6 s / 0.9 s. On an agy chat with no title model,
the second call is a **second whole agy session**. Fix: `TitleGenerator` holds a per-chat in-flight set
(`crates/engine/src/session/titles.rs`). A call for a chat whose generation is still running is left to that generation, and the
guard is released when the generation ends, so a failed one can still be retried. Test
`a_chat_being_titled_is_not_titled_twice_at_once` (paused time, gated fake harness) **fails before** ("a second title run started for
a chat already being titled") and passes after. After the restart, one helper call per chat (`agy-t3`, `cl-t3`).

**Observability (`a5130bbf`).** `helper_model::complete` now logs each helper completion once at info: runtime, model, `service` or
`one-shot`, ms, ok. It logs no prompt or answer text. Before this, nothing in any log said which model titled a chat, so step 1's
"driver log shows model hydrogen" could not be checked. The timings above come from this line.

### Findings not fixed (open)

- **R8-2. `cypher-update` (and three more crates): root cause traced to a dial storm on this Mac, product cause not found.** See the
  gates section. *Fixed in step 2b below* (a nudge ended the backoff wait; both registry and chat2).
- **R8-3. On a fresh engine dir, ripgrep is downloaded twice at once.** The chat's driver and the title helper's driver both logged
  "ripgrep not found. Downloading…" at 18:43:04. The chat's attempt **failed at 10 s** ("The operation was aborted due to timeout"),
  and the helper's finished after 22.5 s, which made the first agy title take 26 s. It is a Runtime matter (two driver processes, one
  shared `agent/bin/rg`), and it would hit the first chat on any fresh install whose first turn starts a helper. Not fixed in this
  step: there was no time for a Runtime change plus re-staging. *Question for the owner:* (a) a lock file around the download so the
  second process waits for the first (recommended); (b) ship `rg` inside the Runtime; (c) leave it (once per install).
- **R8-4. A command killed by Stop is counted "1 failed"** in the run header ("Ran 1 command · 1 failed" above "Stopped"). It reads
  better as "1 stopped". This is wording, not behaviour, and not fixed: it touches the shared `tool-summary-v1.json` rule on both
  clients (round 6's lesson). *Question:* change it to "stopped"? Recommended: yes, in the next UI round.
- **R8-5. While an escalation card waits, the header says "Ran 3 commands · 1 blocked".** It counts the blocked and the pending
  escalation as run, and settles to "Ran 1 command · 1 blocked · 1 denied" after the answer. Minor, not fixed.
- **Rig:** the dev-capture `scroll` line does not scroll the Settings page. It is a rig gap, so the Titles sentence was not seen.

### Final gates

Code head `71e4fca1` (the report commit after it changes only docs and screenshots).

| gate | result |
|---|---|
| `env -i HOME=$HOME PATH=<csa2 node-v24.24.0>/bin:/usr/bin:/bin:/usr/sbin:/opt/homebrew/bin npm --prefix pi-runtime test` (no install), in the sandbox | **854 tests: 853 pass, 0 fail, 1 skipped** |
| staged suites, all 19 files against `target/agy8/stage` (absolute path), `--test-timeout=120000`, each file under the new **process-group alarm** `target/agy8/pgalarm.pl` (300 s; on expiry TERM then KILL to the whole group, and any leftover child is killed when the file ends; proven on a `sh -c 'sleep & sleep'` dummy: rc 124, no `sleep` left) | **70/70.** 15 files in the sandbox (45 tests), plus 4 outside (`claude-driver/models` 2, `agy-driver/bash` 4, `extensions/cypher-permissions` 18, `extensions/cypher-permissions-proxy` 1). No staged process left afterwards |
| `cargo fmt --all --check` | clean |
| CI headless test stage (`scripts/check.sh rust-test`, then the same `cargo test` with `--no-fail-fast` so every binary reports), outside the sandbox | **1970 passed, 10 failed.** Engine lib **572/0** (571 + the new title test), engine `it` **453/0** (5 ignored), all other binaries green **except four loopback-network binaries**: `cypher-net` lib 11/4, `cypher-rpc` `device_room` 23/3, `cypher-sync` `registry_transport` 10/1, `cypher-update` lib 25/2. Every one of the 10 is a wait on a loopback dial (`Operation timed out (os error 60)`, `Elapsed`, "saw 6 dials"). **Re-run as built, alone, at 19:09:55–19:10:07: 15/15, 27/27, 26/0 (1 ignored), 11/11.** See below |
| CI headless clippy (`--no-default-features <14 crates> --all-targets -D warnings`) | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo test -p cypher-ui --lib --locked` | **1399 passed, 0 failed, 1 ignored** |
| `xcrun swift-format lint --strict -r apps/ios/Cypher apps/ios/CypherTests` | clean |
| iOS CypherTests, full (`-scheme Cypher`, `-only-testing:CypherTests`, Xcode 27.2, own simulator `agy8s2` `DB324E9F-A714-4092-A7C0-1801745232D7`, iOS 27.2) | **950 tests, 6 skipped, 0 failures** (205 s). Simulator **deleted** afterwards |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

**`cypher-update` and the loopback failures: what I saw, what is ruled out.**

- It is **not `cypher-update`'s bug**, and not a single crate's. Four crates failed in the same run, and every failure was a loopback
  dial that timed out. The failures include `all_failures_surface_the_last_error`, a connect to a **closed** loopback port that must be
  refused at once and instead hung.
- **The machine's loopback stalls, independent of the tests.** A probe (`target/agy-round8/loopprobe.sh`: `nc -z -G 3 127.0.0.1 1`
  every 0.5 s, outside the sandbox) ran from 19:09:55. It saw closed-port connects hang the full **3 s instead of being refused**
  at 19:10:22, 19:10:25, 19:10:36, 19:10:40, 19:10:58, 19:11:01, 19:11:13–19:11:27, with up to **31 loopback sockets in
  `SYN_SENT`**. All of this was **after** the four test binaries had finished (19:10:07).
- **Every loopback `SYN_SENT` socket belongs to pid 18047, round 7's engine** (`CYPHER_DATA_DIR=…/dev-engine-agy-round7`, started
  15:27). It dials its local Edge `127.0.0.1:27691`, which has had no listener since round 7's wrangler died. Its log has **253 213
  lines** of `registry dial failed; backing off`. The count was 356 in the minute of 15:47 (when the Edge died) and 1 432–1 970 per
  minute after, with peaks of **331 per second** (19:12:36). Several lines share the same millisecond. Its source ports advanced by
  about 4 000 in 20 s. So the "backing off" is not backing off, and this one process floods loopback with refused SYNs. While it does
  so, other processes' loopback connects intermittently get no answer. Step 1's two failures (2/27, 6/27) and these fit the same
  pattern: they pass alone in a quiet moment and fail in a burst.
- **Ruled out:** the application firewall (off), stealth mode (off), `net.inet.tcp.blackhole` (0), listen-queue overflow (0),
  step 1's suspected surviving test child (none this time; no staged suite ran during the headless stage). A single registry client
  against a refused socket with a failing (fast or 20 ms) HTTPS transport backs off correctly: **3 pulls in 1.5 s**. That was a
  throw-away test, reverted.
- **Not found:** what in round 7's engine turns the back-off into a storm. It sits above one `RegistryClient` actor: something keeps
  re-creating or re-waking registry clients, or there are many. Finding it needs that engine's state, and **round 7's instance is the
  owner's and was not touched** (no stop, no restart, no sampling beyond `lsof`/`ps` and reading its log). The kernel-side mechanism
  (why refused loopback SYNs at ~300/s make other connects hang) is inferred, not proven. Proving the causal link needs that engine
  stopped: then the probe should show no 3 s hangs and the four binaries should pass in the full stage. That is one paste for the
  owner (`CYPHER_DEV_MODE=dev CYPHER_DEV_INSTANCE=agy-round7 target/agy-round7/dev-instance.sh stop all`, run in the agy-round-7
  worktree). **This is a real product bug, not a test bug:** an engine whose Edge is unreachable must not redial hundreds of times a
  second. It belongs in the next round, starting from round 7's engine log and the `registry` client's creation path in
  `crates/engine/src/host/workspace_host/sync.rs`.

### Where this brief (and step 1's) was wrong (unsoftened)

- **"a Pi chat from its provider's small model if a Pi provider is available on this instance"**: the only Pi provider on a fresh
  instance here is `claude-bridge`, and a Pi chat on it **is not a Pi run**. The engine moves it to the native Claude runtime. So the
  "Pi" live title is the Claude path again. A real Pi-provider title needs an API key that this rig does not have.
- **"iPhone leg only if round 7's local-Edge rig can be reused"**: round 7's report says its Edge was "left running". It was **not
  running** (nothing listens on 27691). Its engine has been storming that dead port since 15:47, which is the root of the gate
  failures above.
- **"run `size 1200 800` via drive.sh before clicking"**: needed, as stated. But the rig cannot scroll a Settings page at all, so
  "the Settings → Titles sentence shows while unset" could not be checked on screen with this rig.
- **Step 1, "What step 2 must check live": "The driver log shows a one-shot start with `model: gemini-4-hydrogen`, `tools: []`,
  `persistSession: false`"** is wrong: the driver log records none of those fields. It shows only `policy: start chat=-
  level=read-only`. The model was visible only after this step added the engine log line (`a5130bbf`). `tools: []` and
  `persistSession: false` remain test-pinned (`a_one_shot_helper_run_is_held_to_no_tools`); live, the only evidence is that no hook
  call came from the helper session.
- **Step 1's gate note** that the surviving `cypher-permissions-proxy` child "may have caused" the `cypher-update` failures is very
  likely wrong. No such child existed this time, and four crates failed the same way while round 7's engine was storming loopback.
- **Step 1's open question 1 assumed** each agy reading is "a whole agy session" and might be slow. It is a whole session, but a
  cheap one: about 1.3 s to start and about 5 s in all.
- **This brief, "Use a fresh engine dir" / "first sandboxed command latency"**: on a fresh engine dir the first-turn cost is
  dominated by the duplicate ripgrep download (R8-3), not by the sandbox compile (2.8 s, the known first-index wait).

### Ship order

Together with main's wave 1: **desktop and iOS first, then a Runtime above 1.10.0.1** (bump `pi-runtime/release.json`), with
`MIN_PLUGIN_VERSION` still **1.0.2**. This step changed only the engine (desktop), and nothing in `pi-runtime/` or iOS. The order
matters for round 8 because the helper rule and the title fix are engine-side. An old engine against the new Runtime keeps round 7's
behaviour, and the new engine against Runtime 1.10.0.1 works too (an agy one-shot needs no new Runtime field; `tools: []` is enforced by
the driver's existing hook). The Runtime bump carries rounds 4–7's Runtime fixes (A3 consent-folder probe, `read_terminal` deny,
subagent `isError`, sandbox DNS socket, and the rest).

### PR description draft (agy → main)

> **Antigravity runtime, rounds 4–8**
>
> This branch adds Antigravity (agy) as Cypher's third runtime. Cypher drives unmodified `agy` over ACP (Antigravity Additional
> Terms cl. 6: supported interface only, never its token, never a model proxy). It is on top of main `585199ac`.
>
> - **Runtime (Pi Runtime > 1.10.0.1, plugin ≥ 1.0.2):** agy driver with a permission hook bridge and watchdog; every agy tool call
>   goes through Cypher's permission policy (fails closed: agy refuses to start while permission control is off). Shared sandbox
>   fixes found on agy that also apply to Pi and Claude: escalated redirects get a card (A1), DNS inside the sandbox (A2), consent
>   folders under launchd no longer cut the home index (A3), `read_terminal` denied, subagent failures are errors, no home-wide `**`
>   deny globs.
> - **Engine/desktop:** agy chats, model picker tab with the account tier, Settings → Agents → Antigravity, background subagents,
>   steers, "Stopped" mark, footers name the model. Helper model rule (round 8): titles and progress readings use the chat's
>   provider's smallest model (table `protocol/vectors/helper-model-v1.json`), else the chat's model; a set title model wins. agy
>   helpers are one-shot Hydrogen sessions on agy itself with no tools. The slash menu hides what a runtime never runs (one rule over
>   `commands-v1.json`). A chat is no longer titled twice at once.
> - **iOS:** the same command, tool-summary, todo-chip and status vectors; read-only Settings → Antigravity; a `SessionStore`
>   projection livelock fixed (N7).
> - **Ship order:** desktop + iOS, then the Runtime above 1.10.0.1. Old clients are safe (new fields are optional).
> - **Sync:** a local write or a re-run HTTPS cycle no longer ends a reconnect backoff (registry and chat2): with the Edge refusing,
>   that redialed hundreds of times a second (R8-2, step 2b). Main has the same bug.
> - **Known open:** duplicate first ripgrep download (R8-3). Reports: `docs/development/agy-round-{5a,5,6,7,8}.md`.

### End state

- **Instance `agy-round8` left running** (engine + UI, launchd job `dev.cypher.agy-round8`, local mode, idle, no title model set) so
  the owner can see the one thing not seen on screen: Settings → Agents → scroll to "Automatic titles", where the sentence should
  read "If you don't choose one, each chat uses a small model from its own provider, or its own model." Its chats are the ones in
  the screenshots.
  - Status: `CYPHER_DEV_MODE=local CYPHER_DEV_INSTANCE=agy-round8 target/agy-round8/dev-instance.sh status` (this worktree).
  - Stop it all: `CYPHER_DEV_MODE=local CYPHER_DEV_INSTANCE=agy-round8 target/agy-round8/dev-instance.sh stop all`, then
    `launchctl bootout gui/501/dev.cypher.agy-round8`.
- Simulator `agy8s2` `DB324E9F-A714-4092-A7C0-1801745232D7`: **deleted**. No other simulator created.
- **Not touched:** `agy-round5/6/7`, `perm-cards`, the installed app, `~/.cypher` data. Round 7's engine (pid 18047) is still
  running and still storming `127.0.0.1:27691`. It is the owner's to stop (see R8-2).
- The test file `~/.cypher-development/agy8-outside-a1.txt` was never written (A1 denied).
- Left on disk: `target/agy-round8/` (rig, logs, captures, `loopprobe.sh`/`.log`, `net-rerun.sh`, gate logs), `target/agy8/`
  (stage, `staged.sh` now using `pgalarm.pl`), `target/ios-unit-tests/` (derived data). Nothing pushed, no PR, no tag, no version bump.

## Step 2b — registry dial storm (R8-2), fixed

Follow-up session (Opus 5.5, `PI_MODEL=claude-opus-5-5`), 19:30–19:45 UTC, on `cypher/agy-round-8` from `769c5a20`. Commit only.

### Evidence (read-only, the owner's `agy-round7` engine, pid 18047)

- `~/.cypher-development/dev-engine-agy-round7/logs/cypher-headless.log`: 288,460 lines of
  `WARN cypher_sync::registry::actor: registry dial failed; backing off error=… 127.0.0.1:27691: Connection refused` by 19:39 UTC.
  Consecutive lines are **~1.3 ms apart**. They come in **bursts of 70–330 dials inside ~100 ms, about once a second** (19:30:40.9:
  248, 19:30:42.0: 167, 19:30:43.2: 160, 19:30:43.8: 145, …), with quiet gaps between.
- Nothing else is interleaved inside a burst: no other registry line (only six "registry dial timed out" in the whole log, at 16:01–
  16:02), no client re-creation. Between bursts only `chat2 dial failed` (a few per second, many "Operation timed out") and
  `device-room: host session failed` every ~5 s — those two pace correctly.
- So one registry client redials without waiting. In `crates/sync/src/registry/actor.rs`, `wait_backoff` returned
  `Waited::Nudge` on **`nudge_rx`** (a registry write — `WorkspaceHost::mutate` nudges on every write) **or `sync_rx`** (the HTTPS
  cycle asking to run again), and every caller then fell through to `continue`/the loop head: **an immediate redial, with the backoff
  neither waited nor doubled**.

### Cause

A self-feeding loop between the dial and the HTTPS fallback (`hedged_sync`), live whenever the dial fails faster than the HTTPS cycle
(a dead loopback Edge: the dial is refused in the kernel, the HTTPS request goes through the HTTP client first):

1. the dial is refused → `hedged_sync()` → the previous HTTPS cycle is still running, so `sync_again = true`;
2. `wait_backoff` starts; the running cycle ends, sees `sync_again`, sends on `sync_tx`;
3. the wait ends as `Nudge` → `hedged_sync()` starts a new cycle → **redial at once** → back to 1.

One iteration per HTTPS cycle — milliseconds. A burst stops when, by chance, the cycle finishes before the dial fails (no
`sync_again`, so a real wait follows); the next registry write (a nudge) ends that wait and starts the next burst — hence the ~1 s
bursts. Step 2's isolated `registry_transport` variants could not show it: their `FakeTransport` answers at once, so the cycle never
outlives the dial.

The chat2 client (`crates/sync/src/chat_client/actor.rs`) has the **same shape** (`Waited::Nudge` on `nudge_rx`/`http_sync_rx`,
plus the cycle re-signals while rows stay pending). It did not storm on `agy-round7` only because its dials there mostly *time out*
(slower than its HTTPS cycle); with a refusing Edge it storms the same way (test below: 800 dials in 4 s). `cypher_rpc`'s device-room
relay has no nudge in its wait and paces at its retry — not affected.

**Main has the bug.** `origin/main` = `585199ac` carries the identical `Waited::Nudge` arms in both actors (5 occurrences each; the
registry one dates from the initial commit). So the fix should also go to main on its own, ahead of the agy branch, if the agy PR is
not imminent: any user whose Edge is unreachable (offline Mac with a refusing proxy, a dev engine whose Edge died) gets it.

### Fix (one rule in both actors)

A backoff ends **only** on its deadline, a system wake, a sibling dial success, or shutdown — **never on a nudge**. `wait_backoff`
now pins one deadline and loops: a local write or a re-run request is served **inside** the wait (`hedged_sync()`, i.e. over HTTPS at
once, as before) and the wait goes on. `Waited::Nudge` is gone from both actors.

- A genuine wake still redials once: `Woke` (system resume) resets to the base backoff, as before.
- Registry, aligned with chat2: a sibling dial success (`subscribe_online`) is now `Waited::Online` — redial now but **keep the
  earned backoff** (it used to reset to 250 ms, so a sibling that flaps could pace the registry; chat2 learned this in 0.4.12).
- Closed channels can no longer spin the wait: the nudge arms match `Some(())`, and a closed shutdown watch counts as shutdown.
- No retries, no longer timeouts.

Writes made during an offline backoff still reach the server at once over HTTPS (asserted below); only the WebSocket redial waits.

### Fail-before tests (paused clock, refusing counting connector, HTTPS that fails 5 ms later)

- `crates/sync/src/registry/backoff_tests.rs` (new, `#[cfg(test)]` in `registry.rs`):
  `a_refused_dial_backs_off_while_its_https_cycle_reruns`, `local_writes_during_a_backoff_go_over_https_without_redialing`.
- `crates/sync/src/chat_client/tests/recovery.rs`: the same two for chat2.
- **Before the fix (actor files reverted, tests kept): all 4 FAIL** — registry 800 and 828 dials in 4 s, chat2 800 and 831 dials in
  4 s, where the backoff allows 5. **After: all 4 pass**; the write test also asserts ≥ 30 HTTPS cycles (each write served).

### Gates (this step)

| Gate | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo test -p cypher-sync --features cypher-sync/mock-server` | pass — lib 93, registry_client 12, registry_edge 0 (2 ignored), registry_transport 11, shipped_decoders 4 |
| headless clippy (`scripts/check.sh` set, `--no-default-features --all-targets -D warnings`) | pass |
| workspace clippy (`--workspace --all-targets -D warnings`) | pass |
| `cypher-net` lib + `cypher-update` | pass (15 + 27) |
| `cypher-rpc --test device_room` | **fails intermittently: 1, then 6 of 26**, a different set each run, all on loopback (5 s "host connected" waits, a 3-attempt ladder seeing 2). The test from the first failure passes 3/3 alone. cypher-rpc does not depend on cypher-sync. |
| `cypher-engine --lib` | 569 pass, **3 fail** (`auth::tests`, loopback `Operation timed out` (errno 60) connecting to a *listening* test server); `auth::tests` alone: 27/27 twice |

The loopback failures are the environment step 2 traced: the owner's **`agy-round7` engine (old binary, pid 18047) is still storming**
(about 180–330 refused dials per burst at 19:35) and these failures will keep appearing on this Mac until that engine is stopped or
rebuilt with this fix. Not stopped here (not mine). A closed-port probe at 19:37 was fast (40 connects, max 2.4 ms), so the hangs are
intermittent, as in step 2's probe (3 s hangs at 19:11).

For the owner, from the agy-round-7 worktree:

    CYPHER_DEV_MODE=dev CYPHER_DEV_INSTANCE=agy-round7 target/agy-round7/dev-instance.sh stop all

### Not done / not verified

- **Not reproduced live** on a rebuilt engine: that needs a launchd restart of my `agy-round8` instance in dev mode and stopping its
  Edge, both approval paths in an unattended run. The mechanism is proved by the deterministic tests, which reproduce the storm's
  shape exactly (one dial per HTTPS cycle); that the *live* bursts are this loop is inferred from the line timing (the HTTPS cycle's
  own failures log at debug, so they are not in the warn-level log).
- Why chat2 dials on agy-round7 sometimes *time out* on a dead loopback port (instead of being refused) was not investigated; it
  fits the machine-wide loopback trouble the storm causes.
