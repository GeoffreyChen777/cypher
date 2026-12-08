# Antigravity (agy) as a third Cypher runtime — final report (step 4)

Branch `cypher/antigravity` (worktree `cypher-antigravity`). Commit only: nothing pushed, no PR, no tag.
Head: the commit that adds this version of the report (parent `4c5f52da`); `git log -1` gives the sha.

**Status at this version (03:10 UTC):** Phase A is done: engine fixes, the terms guard, and tests for items 14/15.
The gate fix landed as `4c5f52da` (by the "2a (cont.)" session) at 02:54. Root cause: Cypher's permission control
was off in the rig, and the policy then auto-approved every agy call. Phase B ran live on the `agy-desktop` instance with the
stage refreshed to `4c5f52da`: 13 agy turns plus 1 Claude turn. **The permission gate now works live**: writes outside
the project, sensitive reads and an unreachable driver all go through Cypher. **There are three new defects** (the steer split, a silent end after
an owner's Deny, no subagent tool on agy), and there is one log loop (the staged suite's failure and the test orphans are fixed in `2126e02b`); see "New findings".

## Commits on the branch since `04b9632b`

(`git log --oneline 04b9632b..HEAD`, newest first; step 4's are marked ★)

| sha | subject |
|---|---|
| ★ `2126e02b` | agy driver tests: the staged suite turns Cypher's permission control on, bounds each test and kills its drivers; the hung-hook fixture exits by itself so runs leave no orphans |
| ★ `68a9e834`, `54689322` | Antigravity: step 4 report (later versions) |
| `4c5f52da` | agy driver: fail closed when Cypher's permission control is off; no 'allow' inside Cypher; decision logging; plugin 1.0.1 (2a cont.) |
| ★ `f0cfdbc6` | Antigravity: step 4 report (first version) |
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
| cypher-engine lib (full) | 539/0, 2 ignored | rerun now (02:00, after step 4's engine commits) |
| cypher-engine `it` (full) | 436 passed, 6 failed in the sandbox, 5 ignored; the 6 (`repos_diffs_terminals` ×5, `terminal_stream_proxies_over_the_relay`) rerun outside the sandbox: 26/26 in their filter | rerun now |
| cypher-engine `it`, `turns::antigravity` | 12/0 | rerun now (after `ce2b0eb3`) |
| cypher-proto + cypher-harness (full) | 427/0 (proto 190, harness 237 incl. 3 new) | rerun now |
| clippy engine + harness, all targets | clean | now |
| `cargo fmt --all --check` | clean | now |
| pi-runtime agy suites (`agy-driver/driver.test.mjs` + `mapper.test.mjs`, fake agy) | 76/0 | rerun now at `2126e02b`, `--test-timeout=120000`, 11.7 s; no orphan `hang.mjs` left after the run |
| pi-runtime `agy-driver/driver.staged.test.mjs` (stage at `4c5f52da`, fake agy) | **2/0**, 2.9 s | rerun now at `2126e02b` with `--test-timeout=120000` |
| pi-runtime full `npm test` | **not rerun in step 4** | — |
| cypher-rpc | 46/0, 2 ignored | 2b (not touched since) |
| cypher-doc | 157/0 | 2b (not touched since) |
| cypher-ui (full) | 1367/0, 1 ignored | 3a (crates/ui not touched since) |
| iOS `CypherTests` | 898/0 | 3b (apps/ios not touched since) |

**Staged suite:** at `4c5f52da` it failed, then hung (the fix session saw it hang for over an hour under
`--test-timeout=0`; my 03:01 rerun failed the chat-turn test and was killed after about 110 s). The cause: the test's
scratch agent dir had no `permissions.json`, so 4c5f52da's (correct) fail-closed rule refused the start; the failed wait
then left the spawned driver alive, holding the event loop open. Fixed in `2126e02b` (test only):
- `{"enabled": true}` is written to the scratch agent dir;
- every spawned driver is SIGKILLed in `after()`;
- each test has a 90 s timeout.

Rerun: 2 pass, 0 fail; the driver logs `enforcing=true … available=true` and `hook call_1 read_file → auto_approve`.

## The 16-item checklist

Legend: **seen** = observed live on screen in the `agy-desktop` dev instance (Antigravity 1.5.25, `gemini-4-hydrogen`,
thought level Low, stage at `4c5f52da`, permission control ON, approvals "assisted" with no reviewer model, so the
owner decides); **tested-only** = automated tests only; **not-done**. Screenshots are in
`~/.cypher-development/local-ui-agy-desktop/capture/s4-*.png`.

| # | item | state | evidence |
|---|---|---|---|
| 1 | Enable in Settings → Agents; detection + signed-in | seen (3a) + RPC now | 3a screenshots; now `GetAntigravityStatus{probe}` → installed 1.5.25 at `/opt/homebrew/bin/agy`, plugin connected 1.0.1, signedIn true, tier null |
| 2 | New agy chat: streaming, thinking, title, usage ring | seen, except thinking | `s4-t3stream`: text streaming with "Untangling… 3s"; auto title "Testing Tool Permission Bou…"; the usage ring shows at the composer's right edge (not inspected in detail). No thinking block appeared at level Low |
| 3 | Write + shell decided by Cypher, no agy prompt bypassing it | **seen** | `s4-t1a/c`: `Run ls` → "Allowed earlier" (Cypher policy); `Write ~/cypher-agy-perm-check/step4.txt` → Cypher's card "Writes outside the project"; I denied it → "Denied", and the file was never created (`ls` after). No agy-native prompt appeared |
| 4 | `secret.env` read denied by Cypher, model sees the reason | **seen partly** | `s4-t2a`: Cypher's card "Reads a sensitive file … rule `**/*.env`"; I denied it → "1 denied", nothing read. **The model never answered** after the owner's Deny: the turn ended silently (finding N2). The hook-deny path does carry the reason to the model (item 5) |
| 5 | FAIL-CLOSED when the hook bridge can't decide | **seen** (unreachable driver) + tested | `s4-t7failclosed`: with the driver's socket folder `chmod 000` (restored right after), a plain workspace read was denied by the bridge, and the model quoted "Cypher policy: the chat's driver is not reachable (EACCES)". Driver tests cover a dead socket, a rogue tool_call (cancel), and no socket/bad stdin. **Not live:** a bridge process that hangs or crashes inside agy (design R1) |
| 6 | Cypher MCP tools (questions, subagent child chat, memory) | questions seen; **subagent: missing (defect N5)**; memory not run | `s4-t6/t6b`: a question card "Do you prefer red or blue?", answered Blue → the model replied "You chose Blue." `s4-t8sub`: asked to use Cypher's subagent tool, the model listed its Cypher tools as only `mcp_cypher_request_permission`, `goal_complete/blocked/wait`, `memory`, `search_history`, `read_history`. **There is no subagent tool**, so no child chat. The list does answer 2b's open question: the goal tools reach agy. Memory in a workspace run was not exercised |
| 7 | prompt addendum in effect | seen | `s4-t6`: the model quotes Cypher's tool notes ("mcp_cypher_request_permission: …") |
| 8 | steering mid-turn splits at the right place | **seen — defect** | `s4-t3split`: the steer bubble cut answer item "40. There" mid-sentence; the rest ("are around 300 recognized species…") landed after the steer, then "STEERED" (finding N1) |
| 9 | Stop cancels within ~1 s | seen | `s4-t4stop1s/4s`: 1 s after Stop the text stood still at "34. … rising" with the send button back; unchanged at 4 s |
| 10 | engine restart → resume with context | seen | engine + UI restarted (`stop all`/`start`); `s4-t5resume`: "The single word was STEERED, and the first list was about octopuses." |
| 11 | fork | seen | fork icon under the newest answer → new chat; `s4-fork2`: "The second list was about squid." with no hand-off notice (agy `session/fork`) |
| 12 | hand-off Pi → agy → Claude | seen as **agy → Claude → agy**; Pi leg not-done | `s4-h1`: "Continued on Claude Code from the earlier conversation", Claude Opus 5.5 recalls both lists (1 Claude turn); `s4-h2`: "Continued on Antigravity…", and agy recalls what Claude said. This dev instance has no Pi provider (the picker lists only Claude-subscription and Antigravity rows), so no Pi turn could run. Pi→agy and the row-written-first cases are engine-tested (step 4's tests) |
| 13 | phone sends + answers a card | not-done | the agy-desktop instance runs in `local` mode with no Edge. A phone needs a dev-mode engine registered to a local wrangler Edge, a CypherDev build on simulator F6C6C50A… and a sign-in. That is well over the 20-minute budget on this loaded Mac, alongside the live checks. iOS is covered by 3b's 898 unit tests and fixture screenshots only |
| 14 | peer question never on agy | tested-only | unit `a_peer_question_never_routes_to_antigravity`; `it` `a_peer_question_to_an_antigravity_workspace_runs_on_pi`, `a_peer_question_picked_on_antigravity_runs_on_pi` (new); harness `a_peer_question_never_reaches_agy`; driver "peerRun: refused before agy starts" |
| 15 | agy missing / signed out → clear message, no crash | tested-only (+ the off-control refusal seen) | harness `a_vanished_agy_is_not_installed_before_any_driver_starts` (new), `signed_out_and_a_stale_plugin_end_the_turn_with_fixed_texts`, `a_signed_out_agy_lists_no_models_and_says_so`. Not live: `/opt/homebrew/bin/agy` is a fixed detection fallback, so PATH can't hide it, and signing out would change the owner's login. Seen instead: with permission control off, every send ended with the clear "Antigravity chats need Cypher's permission control… Turn it on in Settings → Permissions." (`s4-start`) |
| 16 | no Cypher code names agy's tokens/keyring | tested | `agy_never_names_credentials.rs` 2/0 |

## New findings in step 4 (not fixed; for the owner / next step)

- **N1 — the steer split falls where the steer arrived, not at agy's boundary.** agy finishes the first prompt's
  text after the steer is queued. The chat shows the steer bubble mid-sentence and the first answer's tail
  after it. The design's "the first prompt's early `end_turn` marks the Steered boundary" does not hold
  live: the text that streams before agy's `end_turn` belongs to the first answer. Driver test "steering:"
  passes because the fake agy does not stream across the steer.
- **N2 — an owner's Deny on an agy permission card ends the turn with no model text.** This happened twice (the
  write in turn 1, the `.env` read in turn 2). The rejected `request_permission` seems to end agy's turn, so
  the model never says why and never goes on to the next step (turn 1's third step never ran). The hook-deny
  path (item 5) keeps the turn going and carries the reason. Possible fix: the driver denies through the
  hook (`force_ask` → answer the owner's Deny as a hook deny with a reason) rather than rejecting the request.
- **N3 — "re-dispatching steer orphaned by a dying run" repeated 10× in 4 s** on the old chat at 02:03, while
  permission control was off. Each re-dispatch started a run that was refused at once, which left 8 identical
  error cards in the chat (`s4-start`). Bounded in this case, but a refused start should not re-dispatch
  a steer.
- **N5 — agy chats have no Cypher subagent tool.** The chat's MCP toolset (as the model lists it) lacks `subagent`,
  while the design (R5, runtimes.md §6.4) denies agy's own `invoke_subagent` and points to "the subagent tool". So an agy
  chat currently cannot run a subagent at all. This needs the subagent tool in the driver's Cypher MCP server.
- **N4 — orphaned test processes: fixed in `2126e02b`.** Cause: when a test ends, the fake agy dies and leaves the
  hook's `sh ./scripts/gate.sh` orphaned, still waiting on `node hang.mjs` (a bare `setInterval`), so each
  `driver.test.mjs` run left 10 `sh` + `node` pairs behind. The fixture now exits by itself after 10 s, far longer
  than the 100–300 ms the tests wait, or as soon as its parent changes. A run at 03:08 left no orphans (checked 12 s later).
  Earlier orphans are still alive and were not killed, as instructed: 10 pairs from 02:54 (the fix session's run) and
  10 pairs from my 03:00 rerun (old fixture). List them with `ps -axo pid,lstart,command | grep hang.mjs`.
- `tier` is still `null` in `AgyStatus` (3a finding 2).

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
- **The 3a blocker was not a gate bug in the hook path: Cypher's permission control was off in the rig.** With it off, the
  policy library approves everything, so the hook said `auto_approve` to every call, read-only included (fixed in `4c5f52da`:
  an agy chat now refuses to start unless the policy can enforce). 3a's brief and report assumed the gate was being bypassed.
- **"The fix lands by ~02:40"**: it was committed at 02:54, and its staged suite hung for over an hour with no test timeout.
- **"Writing the pick to the row first defeats the switch rule" was right, and it went further**: it also filed the session
  being left under the wrong runtime key (the "from" side), not only the switch decision (fixed in `36032667`).
- **"Handoff Pi → agy → Claude" can't run live on agy-desktop**: that instance has no Pi provider, so its picker lists only
  Claude-subscription and Antigravity rows.
- **"Verify item 15 on the dev instance with PATH lacking agy"**: impossible on this Mac without
  uninstalling — detection also checks the fixed `/opt/homebrew/bin/agy` (step 4).

## Changes made to `~/.gemini` (with undo)

| change | by | undo |
|---|---|---|
| plugin `cypher-antigravity` installed (00:32 UTC, 1.0.0), reinstalled as 1.0.1 by the fix session (~02:50) | 2a / 2a (cont.) | `agy plugin uninstall cypher-antigravity` |
| plugin `cypher-agy-probe` installed twice | step 1 | already undone both times |
| agy's own conversation records for every agy session of the plan | all live steps | `agy conversations clean` |
| `~/cypher-agy-perm-check/hi.txt` (outside `~/.gemini`, written by agy in 3a's gate test; step 4's `step4.txt` was denied and never written) | 3a | `rm -r ~/cypher-agy-perm-check` |

No token or keyring entry was read by any step.

## Left behind

- Dev instance **`agy-desktop`** (left running). Start:
  `CYPHER_DEV_INSTANCE=agy-desktop CYPHER_HARNESS=pi CYPHER_PI_RUNTIME_DIR=/Users/administrator/.cypher/worktrees/cypher/cypher-antigravity/target/package/cypher-pi-runtime-1.5.2.8-macos-arm64 scripts/dev-instance.sh start`;
  UI only: same env with `restart-ui`; stop: `CYPHER_DEV_INSTANCE=agy-desktop scripts/dev-instance.sh stop all`.
  Data: `~/.cypher-development/local-engine-agy-desktop`, `~/.cypher-development/local-ui-agy-desktop`.
  Project `target/agy-desktop-project`.
- Simulator `agy-ios-3b` (UDID `F6C6C50A-EEC1-42D4-A063-15882700493A`), shut down, not deleted. Build
  products in `target/ios-unit-tests-agy/`.
- In the `agy-desktop` dev instance (its own data only): **permission control turned ON** (`SetPiPermissionSettings`,
  `enabled: true`; agy chats need it now). Two new chats in project `agy-scratch`: "Testing Tool Permission Bou…" and its
  fork (agy → Claude → agy). The 3a chat `389a55d7…` is still at read-only and carries 8 refusal cards (N3).
- `target/agy-desktop-project/secret.env` (fake key, written by step 4 for item 4; `target/` is not tracked).
- The driver's socket folder (`$TMPDIR/cy-agy-cyw9lY`) was `chmod 000` for one turn and restored to 700.
- Engine/UI of `agy-desktop` now run the step-4 build (`target/debug/cypher`, `development,dev-capture`) with the stage at `4c5f52da`.
- Orphaned `hang.mjs` + `gate.sh` pairs from earlier `driver.test.mjs` runs (N4): 10 from 02:54 (the fix session), 10 from my 03:00 rerun. Not killed.
- No extra worktrees from this step.

## Quota used across the plan

- Step 1: 3 turns, ~75k tokens (counting cached reads).
- 2a: ≥5 turns (its own live checks).
- 3a: 5 turns + ~3 probes (no prompt).
- 2a (cont.) fix session: not known to me.
- Step 4: **13 agy turns** (thought level Low, `gemini-4-hydrogen`) + **1 Claude turn** (Claude Opus 5.5, the hand-off check), plus
  one status probe (no prompt). The quota did not run out.
- All on `gemini-4-hydrogen` (free), thought level low; no credits, no paid model.

## What the owner must decide before a PR

1. **The permission-gate blocker is fixed (`4c5f52da`) and seen live** (items 3, 4, 5). Before a PR, decide on **N1** (steer split)
   **N2** (silent end after an owner's Deny) and **N5** (no subagent tool on agy); all are driver work in `pi-runtime/agy-driver/`. Also: agy chats now need
   permission control ON. Decide whether the Settings card should say so before the first send, not only as a turn error.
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
