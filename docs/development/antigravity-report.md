# Antigravity (agy) as a third Cypher runtime — final report (step 4)

Branch `cypher/antigravity` (worktree `cypher-antigravity`). Commit only: nothing pushed, no PR, no tag.
Head: see `git log -1` (this report is updated as step 4 goes on; the version you are reading says its
own time below).

**Status at this version: 01:58 UTC — Phase A done (engine fixes, terms guard, items 14/15 tests);
Phase B (live checklist) not started: the permission-gate blocker fix by the "2a (cont.)" session has
not landed yet.**

## Commits on the branch since `04b9632b`

(`git log --oneline 04b9632b..HEAD`, newest first; step 4's are marked ★)

| sha | subject |
|---|---|
| ★ `85cf053b` | Antigravity: an agy path that is no longer a file is not installed (a run says so before any driver starts) |
| ★ `ce2b0eb3` | Antigravity tests: a peer chat sent with an explicit agy pick runs on Pi and is never marked |
| ★ `0e5a5fd6` | Antigravity terms: a test that fails if any Cypher source names agy's token files, keyring reads or a ~/.gemini path beyond the plugin folder |
| ★ `36032667` | Antigravity routing: decide hand-offs on the chat's runtime marker, not its editable config; stamp the marker on chats created as Antigravity chats |
| `0137ebe7` | Antigravity settings: probe the sign-in state once when the page finds Antigravity on (3a) |
| `74afcc6c` | iOS: the desktop's Antigravity mark; fixture screenshots of the agy picker states (3b) |
| `d5d2d45c` | iOS: Antigravity chats (drive, models, cross-runtime picks with switchRuntime, sign-in note, turn errors, vectors) (3b) |
| `56b5bedd` | Antigravity desktop: picker group and hand-off drafts, Settings → Agents → Antigravity (beta), brand mark, agy slash menu and tool-kind vectors (3a) |
| `9d3580fb` | commands-v1.json: the agy column and the Antigravity table listing (2b) |
| `30c81f5d` | Antigravity fork and rewind (2b) |
| `6c9d76e1` | Antigravity design: command table column note (2b) |
| `0d254986` | Antigravity command table column (design §Q6) (2b) |
| `37d034aa` | Policy parity: agy column in policy-calls-v1.json; every replay row through the agy host adapter (204/204 match Pi and Claude) (2a) |
| `1f1a6475` | agy driver: proto permission kinds on policyAsk, CYPHER_AGY_PATH, a probe's failure as an event error, cancel for a withdrawn elicitation (2a) |
| `eb0de1f6` | agy driver: Runtime entry and real deps, packaging, Runtime 1.5.2.8 (2a) |
| `774c5f82` | Antigravity design: step 2b deviations (2b) |
| `eff39d0b` | Antigravity tests: peer guard end to end, resume pin, old decoders read agy chats (2b) |
| `9c785ce7` | Antigravity engine: hidden off-by-default slot, routing, peer guard, Settings RPCs (2b) |
| `2b92f1ea` | agy driver: ACP client, driver, policy host, hook and MCP bridges, Cypher plugin; fail-closed tests against a fake agy (2a) |
| `38a19f9f` | Antigravity harness: AgyHarness over the driver wire, probe driver, agy detection (2b) |
| `7012799e` | agy driver: tool kinds and ACP mapper against the recorded agy frames (2a) |
| `037ba170` | Antigravity proto: harness id, switchRuntime flag, controls row, agy vector decode (2b) |
| `5679ab18` | Antigravity design: forced read asks and /compact from probe 4; old-client send rule (1) |
| `dd8f2816` | Antigravity runtime: design, ACP vectors from recorded agy frames, probe kit (1) |

## Files touched (summary)

97 files, ~13.4k lines added since `04b9632b`.

- **Design / probes:** `docs/design/antigravity.md` (decisions Q1–Q8, mapping §3, risks §6, deviations §9),
  `scripts/agy-probe/`, `protocol/vectors/agy-acp-v1.json` (recorded frames).
- **Node driver (2a):** `pi-runtime/agy-driver/` (ACP client, mapper, driver, policy host, hook and MCP
  bridges, fake agy, tests), `pi-runtime/agy-plugin/` (the `cypher-antigravity` plugin with the gated
  `PreToolUse` hook), Runtime packaging 1.5.2.8, `protocol/vectors/policy-calls-v1.json` agy column.
- **Rust (2b + step 4):** proto (`HarnessId::Antigravity`, `switchRuntime`, controls row), harness
  (`crates/harness/src/agy.rs`, `agy/{wire,probe,detect}.rs`, shared `claude/session.rs` flavour),
  engine (hidden off-by-default slot, routing + hand-offs, peer guard, fork/rewind, Settings RPCs in
  `crates/engine/src/rpc/antigravity.rs`, command-table column), rpc (6 methods), doc decode test.
- **Desktop (3a):** `crates/ui/src/settings/antigravity.rs` (Settings → Agents → Antigravity (beta)),
  picker group + hand-off drafts, brand mark, slash menu, tool-kind vector test.
- **iOS (3b):** Antigravity chats, picker group and sign-in note, cross-runtime picks with
  `switchRuntime`, turn-error wording, brand mark, tests and fixture screenshots.
- **Step 4 (this step):** `crates/engine/src/session/native.rs` (`chat_runtime`, `chat_runtime_key`),
  `crates/engine/src/host/doc_host.rs` (`route_run`, `switch_runtime`),
  `crates/engine/tests/it/turns/antigravity.rs` (+4 tests), `crates/harness/src/agy.rs` (`agy_path`),
  `crates/harness/tests/agy.rs` (+1), `crates/harness/tests/agy_never_names_credentials.rs` (new), this report.

## Step 4, Phase A: what was fixed

1. **Hand-offs decided on the editable config (3b finding 1) — fixed (`36032667`).** `runtime_switch`
   compared the send with the row's `config.harness`, which any client can rewrite with `setChatConfig`
   before it sends. A picker that writes its pick first therefore hid the hand-off: Pi→agy resumed a Pi
   session id on agy with no brief; agy→Pi filed the agy session under Pi's key. Root cause: the row
   has two facts (where the chat's session is, and what the client picked) and the engine read the
   wrong one. Fix: `native::chat_runtime(row)` — the host-written runtime marker decides
   (`antigravity`, `claude-sdk`, `pi`); an unmarked chat with history ran on Pi (or is a legacy
   `claude-code` chat); a chat that never ran starts where its config says. `runtime_switch` and
   `switch_runtime`'s "from" both use it. The `switchRuntime` rule for old clients is unchanged: an
   agy chat moves only on `switchRuntime: true`. A row a client rewrote without the flag is put back to
   agy (harness agy, agy's default model, same sandbox/effort), so every client reads the runtime the
   chat really runs on.
2. **No runtime marker on chats created as Antigravity chats (3b finding 2) — fixed (same commit).**
   `route_run` stamped `antigravity` only when the row's config was not agy yet. Now the marker is
   stamped whenever the chat runs on agy and lacks it. The peer check runs before any stamping, so a
   peer run never marks a row.
3. **Terms guard (checklist 16) — `0e5a5fd6`.** `crates/harness/tests/agy_never_names_credentials.rs`
   walks every source file under `crates/ pi-runtime/ apps/ scripts/ protocol/` (Rust, TS/JS, Swift,
   shell, Python, JSON; skipping target/node_modules/build output) and fails on: agy/Gemini credential
   file names (built from parts so the test itself names none), keyring reads (`find-generic-password`,
   keytar, `@napi-rs/keyring`, `SecItemCopyMatching`) on a line that mentions agy/Antigravity/Gemini, and
   in code any `~/.gemini` path other than `~/.gemini/config/plugins`. A second test pins the rule on
   good and bad lines. Grep of the tree before writing it: the only `.gemini` references in code are the
   plugin folder (`crates/harness/src/agy/detect.rs:119`, `pi-runtime/agy-driver/driver.ts:352`); the
   recorded frames in `agy-acp-v1.json` carry agy's own `~/.gemini/antigravity-cli/brain/…` artifact
   paths as data (allowed for JSON).
4. **Item 15, agy gone — `85cf053b`.** `AgyHarness::agy_path` now drops a path that is no longer a file,
   so a run on an agy that was uninstalled after Settings found it ends with `AGY_NOT_INSTALLED` before
   any driver starts (before, the driver would have tried to spawn the missing binary).
5. **Item 14, peers — `ce2b0eb3`.** New engine test for the other side of §Q8: a peer chat sent with an
   explicit agy pick runs on Pi and its row is never marked or rewritten.

## Test counts

| suite | result | when |
|---|---|---|
| cypher-engine lib, `session::native` | 10/0 | rerun now (step 4) |
| cypher-engine `it`, `turns::` | 145 passed, 0 failed, 1 ignored | rerun now, after `36032667` |
| cypher-engine `it`, `turns::antigravity` | 12/0 | rerun now, after `ce2b0eb3` |
| cypher-harness `tests/agy.rs` | 13/0 | rerun now |
| cypher-harness `tests/agy_never_names_credentials.rs` | 2/0 | new, now |
| clippy engine + harness, all targets | clean | now |
| `cargo fmt --all --check` | clean | now |
| cypher-proto | 190/0 | 2b |
| cypher-harness (full) | 234/0 | 2b addendum |
| cypher-rpc | 46/0, 2 ignored | 2b |
| cypher-doc | 157/0 | 2b |
| cypher-engine lib (full) | 537/0, 2 ignored | 2b |
| cypher-engine `it` (full) | 432 + 6 pty/relay tests that fail only in the sandbox (26/26 outside) | 2b |
| cypher-ui (full) | 1367/0, 1 ignored | 3a |
| iOS `CypherTests` | 898/0 | 3b |
| pi-runtime agy driver | see 2a's commits; rerun pending | — |

## The 16-item checklist

Legend: **seen** = observed live on screen; **tested-only** = automated tests, not seen live;
**not-done**.

| # | item | state | evidence |
|---|---|---|---|
| 1 | Enable in Settings → Agents; detection + signed-in | seen (3a) | 3a screenshots `settings3/5.png`, `settings-dark-2.png`: off/on, `1.5.25 · /opt/homebrew/bin/agy`, Connected, Signed in |
| 2 | New agy chat: streaming, thinking, title, usage ring | partly seen (3a) | 3a `turn1.png`: auto title, diff card; thinking/usage ring pending Phase B |
| 3 | File write + shell decided by Cypher | **not-done — blocker open** | 3a: writes outside the project and in a read-only chat ran with no card; fix in progress by the 2a (cont.) session |
| 4 | fake `secret.env` read denied, reason to model | tested-only | driver test "real policy: a sensitive read is refused and the reason reaches the model" |
| 5 | fail-closed when the hook bridge dies/hangs | tested-only | driver tests "fail closed: a dead socket…", "rogue tool_call cancels…", "bridge alone: no socket … → deny" |
| 6 | Cypher MCP tools | tested-only | driver test "Cypher's tools over MCP …"; live pending |
| 7 | prompt addendum | tested-only | driver start test ("…the addendum…") |
| 8 | steering split | tested-only | driver test "steering: …" |
| 9 | Stop within ~1 s | tested-only | driver tests "interrupt …", "interrupt fallback …" |
| 10 | engine restart → resume with context | tested-only | engine `it` resume pin (2b); driver "resume and fork" |
| 11 | fork | tested-only | engine `it` fork/rewind tests (2b), driver `session/fork` test |
| 12 | hand-off Pi → agy → Claude | tested-only | engine `it` hand-off tests incl. step 4's row-written-first tests |
| 13 | phone sends + answers a card | not-done | pending |
| 14 | peer question never on agy | tested-only | unit `a_peer_question_never_routes_to_antigravity`; `it` `a_peer_question_to_an_antigravity_workspace_runs_on_pi`, `a_peer_question_picked_on_antigravity_runs_on_pi`; harness `a_peer_question_never_reaches_agy`; driver "peerRun: refused before agy starts" |
| 15 | agy missing / signed out → clear message | tested-only | harness `a_vanished_agy_is_not_installed_before_any_driver_starts`, `signed_out_and_a_stale_plugin_end_the_turn_with_fixed_texts`, `a_signed_out_agy_lists_no_models_and_says_so`; rpc `AGY_NOT_INSTALLED` on enable. Not live: `/opt/homebrew/bin/agy` is a fixed detection fallback, so no PATH trick hides it on this Mac, and signing out would change the owner's login |
| 16 | no Cypher code names agy's tokens/keyring | tested | `agy_never_names_credentials.rs` (2/0) |

(Phase B results replace this table when they land.)

## ToS compliance notes

- Cypher runs the owner's own, unmodified `agy acp` from their install; agy is never bundled or patched.
- Sign-in is agy's own (`agy acp --login` in a terminal, or ACP `authenticate` that opens agy's browser
  flow). Cypher never reads agy's token files or keyring; a test now fails if any source names them.
- The only thing Cypher writes into `~/.gemini` is its own plugin (`agy plugin install`, on the owner's
  Connect click), inert unless the driver sets `CYPHER_AGY_SOCKET`.
- One person's entitlement: a peer's question never runs on agy (engine routing, harness refusal,
  driver refusal; all tested).
- Free model only, thought level low, no credits enabled in any step.

## Facts in the brief that turned out wrong

(collected from every step's report, unsoftened)

- **Writes do ask in ACP default mode** when the hook fails; only workspace reads run unasked (step 1).
- **`terminal-login` is not an ACP auth id** in agy 1.5.25 (ids: `oauth-personal`, `oauth-business`,
  `gemini-api-key`, `agent-platform`); terminal sign-in is `agy acp --login` (step 1).
- **`agy acp` has `--sandbox`, `--agent`, `--add-dir`, `--app-data-dir`, `--process-per-session`,
  `--disable-telemetry`** (still no `--settings`) (step 1).
- **Hooks have `ask` and `deny_unless_prior_grant`** decisions beyond the brief's list (step 1).
- **The vector's `policyAsk` rows used `permission.kind: "write"`/`"read"`**, which are not proto
  permission kinds (`escalate|access|network|tool`); shipped clients would reject them. The driver now
  sends `access`; **`agy-acp-v1.json` itself still carries the wrong kinds** (2b, 3b).
- **`switchRuntime` is `modelOptions["switchRuntime"]: true`, not a `RunRequest` field** (2b: a field
  would have broken crates/ui's literal `RunRequest`).
- **"Settings → Agents enablement via SetHarnessEnabled" was not possible**: shipped clients decode
  `ListHarnesses` strictly, so the agy slot is hidden with its own RPCs (2b).
- **Fork was not "free"**: agy's `session/fork` has no cut point; a fork from an earlier message and every
  rewind start a fresh agy session with a brief (2b).
- **`SessionStarted{harness}` is not stored in the doc** (2b verified).
- **"Connect is for this step" (3a):** the plugin was already installed (00:32 UTC) before 3a began.
- **"The permission card works for agy requests" (3a): not observed** — no agy request asked in 5 turns,
  including two that must ask (the blocker).
- **report-2b's main text says agy chats are not forkable; its addendum and the vector say they are**
  (3b).
- **Both clients write picks to the row before the send** — the brief's switch rule assumed the row
  still named the old runtime at send time; it didn't (3b). Fixed in the engine in step 4.
- **"Verify item 15 on the dev instance with PATH lacking agy"**: impossible on this Mac without
  uninstalling — detection also checks the fixed `/opt/homebrew/bin/agy` (step 4).

## Changes made to `~/.gemini` (with undo)

| change | by | undo |
|---|---|---|
| plugin `cypher-antigravity` installed (00:32 UTC) | 2a's live check | `agy plugin uninstall cypher-antigravity` |
| plugin `cypher-agy-probe` installed twice | step 1 | already undone both times |
| agy's own conversation records for every agy session of the plan | all live steps | `agy conversations clean` |
| `~/cypher-agy-perm-check/hi.txt` (outside `~/.gemini`, written by agy in 3a's gate test) | 3a | `rm -r ~/cypher-agy-perm-check` |

No token or keyring entry was read by any step.

## Left behind

- Dev instance **`agy-desktop`** (left running). Start:
  `CYPHER_DEV_INSTANCE=agy-desktop CYPHER_HARNESS=pi CYPHER_PI_RUNTIME_DIR=/Users/administrator/.cypher/worktrees/cypher/cypher-antigravity/target/package/cypher-pi-runtime-1.5.2.8-macos-arm64 scripts/dev-instance.sh start`;
  UI only: same env with `restart-ui`; stop: `CYPHER_DEV_INSTANCE=agy-desktop scripts/dev-instance.sh stop all`.
  Data: `~/.cypher-development/local-engine-agy-desktop`, `~/.cypher-development/local-ui-agy-desktop`.
  Project `target/agy-desktop-project`.
- Simulator `agy-ios-3b` (UDID `F6C6C50A-EEC1-42D4-A063-15882700493A`), shut down, not deleted. Build
  products in `target/ios-unit-tests-agy/`.
- No extra worktrees from this step.

## Quota used across the plan

- Step 1: 3 turns, ~75k tokens (counting cached reads).
- 2a: ≥5 turns (its own live checks).
- 3a: 5 turns + ~3 probes (no prompt).
- 2a (cont.) fix session: its own (see its commit/report).
- Step 4: 0 live turns at this version.
- All on `gemini-4-hydrogen` (free), thought level low; no credits, no paid model.

## What the owner must decide before a PR

1. **The permission-gate blocker** (3a finding 1) must be fixed and seen live before anything ships.
2. **Release train:** a Runtime release with `agy-driver/` and `agy-plugin/` (bump past 1.5.2.6 — the
   branch packages 1.5.2.8), a desktop release (Settings card, picker), and an iOS build. No iOS
   min-version gate exists; old clients show agy chats read-only.
3. **The packaging script touched another chat's worktree (`ios-chat2-heal`)** during 2a and needed
   owner approval; decide whether packaging must be made worktree-local first.
4. **Open risks from the design:** R1 (a failed hook process lets one workspace read run before the
   cancel; detection not prevention), R2 (agy updates under us; tested on 1.5.25 only), R4 (read-only
   tools other than `read_file` decode as Unknown; policy must force-ask them), R5 (agy's own subagents
   denied by hook), R6 (weekly free quota; ~10.8k input tokens per new session), R7 (`set_model` across
   base models and multi-select questions untested), R8 (signed-out error shape unverified live).
   R3 (old clients' sends) is pinned by tests.
5. `tier` is never surfaced (3a finding 2); `agy-acp-v1.json` still has the wrong `policyAsk` kinds.
