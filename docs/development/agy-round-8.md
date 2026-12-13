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
