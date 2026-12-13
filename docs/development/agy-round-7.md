# agy round 7

## Final (step 3)

Branch `cypher/agy-round-7`, commit only. Ran 2026-12-13, 15:24 UTC onwards, on the Mac mini. Model answering:
`PI_MODEL=claude-opus-5-5`. Base `13add1e2` (step 1's last commit). Step 3's commits: `97788cb4` (A3 root cause under launchd),
`e94aead0` (Titles wording), plus this report. **First version, 16:05 UTC; the phone leg and the gates follow below as they finish.**

### Rig

- Instance `agy-round7` under launchd (`dev.cypher.agy-round7`, plist `target/agy-round7/dev.cypher.agy-round7.plist`): dev mode,
  local Edge `http://127.0.0.1:27691` (wrangler, `target/agy-round7/edge.sh`), Runtime stage `target/agy7/stage` (round 6's stage +
  this head's Runtime sources, re-overlaid after every Runtime commit and checked file by file with `cmp`), driver log
  `target/agy-round7/driver.log`. Permission control on, every approval "Ask me". The owner's agy login (tier Google AI Ultra),
  agy 1.5.25, plugin 1.0.2. The Claude runtime is signed in on this Mac (the instance's default model is Claude Fable 5.2 1M).
- Simulator `agy7s3` `13606832-0C9E-4A29-A42B-7191E10F6257` (iOS 27.2, Xcode 27.2), CypherDev built from `13add1e2`.
- Screenshots: `docs/development/agy-round-7/` (only the ones cited).

### A3 — the blocked listing under launchd, found and fixed (`97788cb4`)

Step 1 measured a complete home walk in 1.4 s from a shell and could not run under launchd. Under launchd it reproduced at once:
the instance's first agy command waited the full 3 s first-index wait (`permissions.compile` 15:29:28.316 → 31.445), and the
instance's `home-index.json` came back **partial, 11 files**, 60 s later.

**Finding the listing.** `sample` of the live `rg --files` child showed 4 walker threads parked in `opendir` → `open`, never
returning. Two one-shot launchd probes (own plists, `target/agy-round7/a3/probe.mjs`, `deep.mjs`) timed every listing:
- Depth 1–2 of the home and `~/Library`: every Full-Disk-Access folder fails **at once** with `EPERM` (Mail, Messages, Safari,
  Cookies, Biome, …, 35 folders). Four **never answer** (cut at 4 s): `~/Desktop`, `~/Documents`, `~/Downloads`, `~/Library/Photos`.
- A full breadth-first walk with the index's own skips plus those four (72 703 folders listed in 7 s): two more never answer,
  `~/Music/Music` and `~/Movies/TV`.
- From a shell the same probes answer everything in 73 ms. So it is the consent prompt a launchd job can't show: the open blocks.

**Fix (table-driven).**
- `pi-runtime/policy/protected-home.ts`: `Library/Photos`, `Music/Music` (MediaLibrary), `Movies/TV` (MediaLibrary) join the
  never-walked table (another app's private library, source `launchd-probe`). A new table `CONSENT_HOME_FOLDERS` names Desktop,
  Documents and Downloads: folders people keep their own files in, so the table's own rule says they must stay walked.
- `pi-runtime/policy/discover.ts`: before a home index walk, each consent folder that exists (macOS only) is probed by
  `probeListing`, which lists it from a child process (`/bin/ls -f`), killed at `CONSENT_PROBE_MS` = 1 s. A blocked open holds that
  child, never one of the driver's libuv threads. A folder that doesn't answer is left out of that walk and named in the index
  (`unreachable`). The index is then complete for everything this process can open, so it is not `partial`. Nothing is lost: a
  command run by the same launchd job can't open those folders either. The next refresh (10 min) probes again.
- Tests (`policy/discover-walk.test.mjs`): "a consent folder whose listing doesn't answer is left out before the walk; the index is
  whole and names it", **fails before** (HEAD's `discover.ts` swapped in: cut at 2 s, `partial: true`), passes after; and "the listing
  probe answers for a folder it can list and not for one that isn't there; consent folders are a macOS table". `protected-home.test.mjs`
  updated for the media rows (still asserts Desktop, Documents, Downloads, Music, Movies stay walked). 12/12 in the two files.

**Measured under launchd** (step 1's own `first.mjs`, run by a one-shot launchd job on fresh agent dirs, `target/agy-round7/a3/first.out`):

| | HEAD before (`13add1e2` policy) | fixed (`97788cb4`) |
|---|---|---|
| first `concretePaths` (incl. Pi's ripgrep download) | 3922 ms / 4055 ms | 3530 ms / 3112 ms |
| first sandboxed command | ≈ 4.0 s / 4.2 s | ≈ 3.6 s / 3.2 s |
| home index written after | **60 555 ms**, partial, 11 files | **2747 ms**, complete, 21 files |
| `unreachable` | — | Desktop, Documents, Downloads |

The first command still takes ~3 s because the first compile waits up to `FIRST_INDEX_WAIT_MS` (3 s) and the ripgrep download
shares that time; the change is that the index is now whole instead of cut. **Live in the instance**: after the stage was
re-overlaid, a new agy chat (`A3 after the fix`) refreshed the instance's partial index to complete (18 files, unreachable:
Desktop/Documents/Downloads) in the background; its compile took 0.11 s. A fresh **engine** dir under launchd was seen only once,
with the old code (the instance's own first command, 3.13 s); it was not repeated with the fix.

### Titles wording (`e94aead0`)

`crates/ui/src/settings/titles.rs`: the hint shown only when `agyUnserved` now reads step 1's text, "Antigravity chats keep their first
message as the title: choose a title model here, or sign in to Claude in Settings → Agents and its smallest model names them."
The test pins the whole sentence (`the_row_says_when_agy_titles_find_no_model`, 1/1). Still `text_muted`. Not seen on screen: on this
instance the Claude fallback answers, so `agyUnserved` is false and the hint is (correctly) not shown.

### Seen live (desktop)

| item | seen | screenshot |
|---|---|---|
| A16b default Neon / A16c tier header | picker's Antigravity tab: heading "ANTIGRAVITY · GOOGLE AI ULTRA", Gemini 4 **Neon** first, rows say only "Antigravity" | `r7-04-picker-agy.png` |
| A18 slash menu | `/explain`, `/scripts` greyed "Not on Antigravity chats yet"; `/fast` absent ("No matching commands"); sent in full it answers "/fast: Fast mode is for Claude chats" | `r7-05-slash-agy.png`, `r7-07-fast-sent.png` |
| A13 title via Claude fallback | the untitled agy chat became "Average Function Implementation Lookup" (engine log `chat auto-titled` 15:40:16; no title model set, so the Claude fallback is the only route) | `r7-08-codesearch.png` |
| A12 footers | agy: "Dec 13, 3:29 PM · Gemini 4 Hydrogen"; Claude: "Claude Opus 5.5" | `r7-02-agy-footer.png`, `r7-12-claude-footer.png` |
| N2 subagent pill | "✕ 2 failed · 1 done" (the model started three; every state is named) | `r7-11-n2-pill.png` |
| N5 "Stopped" | Claude and agy: a stopped turn ends with a neutral "Stopped" rule, footer under it | `r7-13-claude-stopped.png`, `r7-14-agy-stopped.png` |
| N3 composer status | Settings → Permissions off: the agy composer shows "Antigravity chats start only while permission control is on…" and a dim Send at once; back on: line gone, Send dark | `r7-17-n3-off.png` |
| N6 | system-prompt help: "…On Claude it follows Claude Code's own prompt, and on Antigravity agy's own…" | `r7-15-settings.png` |
| A6 3-minute cap | `sleep 200; echo finished-a6`: agy's thought says the command exceeds the single-execution limit; it backgrounds it and polls; answer `finished-a6` after 3 m 42 s | `r7-10-a6-expanded.png` |
| A20 | **not reproduced**: after a UI restart, the never-focused "A6 long command" tab, send, then a sensitive-read card: the history and the new prompt stay above the card | `r7-21-a20-t10.png` |
| A7 `code_search` | **not offered** by agy 1.5.25 to Gemini 4 Hydrogen (0 calls in the driver log; the model said it has no such tool) | `r7-08-codesearch.png` |
| A3 | see above | — |

Sensitive-read card on agy: "Requested by Antigravity · Gemini 4 Hydrogen", target "`.env` · Claude Code scratch folder".

## Step 1 — Runtime + policy

Branch `cypher/agy-round-7`, commit only. Ran 2026-12-13, 14:12–16:15 UTC, on the Mac mini. Model answering:
`PI_MODEL=claude-opus-5-5`. Base `989d7e6e`. Commits: `9b318fa8` (A7), `e5815a71` (N4), `6dbbceca` (A1 Linux),
`f37c5091` (A13), `3e6facb0` (A12 agy driver, asked for mid-run), plus this report. Nothing was seen on screen: no dev instance was
started (launchd needs an approval). Step 3 checks live.

### Per item

| # | item | status | commit |
|---|---|---|---|
| 1 | A7 `code_search` | done, tested | `9b318fa8` |
| 2 | A3 complete home walk | **measured; no code change** (the measurement supports neither pruning nor a longer cap; see below) | — |
| 3 | A1 on Linux | done: Linux CI job written, actionlint + workflow policy pass; **proven only when the PR runs** | `6dbbceca` |
| 4 | A13 routing | done, tested (unit); not live | `f37c5091` |
| 5 | N4 docs line | done | `e5815a71` |
| + | A12 agy footer (orchestrator's add-on) | done, tested (driver suite) | `3e6facb0` |

**A7.** `code_search` is now a row in `AGY_POLICY_TOOLS` (`pi-runtime/agy-driver/policy-host.ts`): `{ as: "tool", pi: "web_search" }`,
the same shape as `search_web`. It goes through Pi's tool gate as `web_search`: the owner's web setting decides, and when it asks,
"Allow for this chat" is offered and holds. No per-tool branch. The shared vector `protocol/vectors/agy-acp-v1.json` now gives
`code_search` the `policy` word `tool` (was `ask`), and `agy-tools.test.mjs` checks the table against it. New vector-driven test in
`agy-driver/driver.test.mjs`: every `policy: "tool"` row (`read_url_content`, `search_web`, `code_search`), under the real policy, gets
the same decision as `search_web`, at most one card per chat, and any card offers "Allow for this chat". With the default config the
web tools are allowed unasked, so on a fresh instance `code_search` runs with no card. Owner: that is what "like `search_web`" means
here. Turn the web tools to "ask" in Settings → Permissions to get one card per chat. The card names the call `web_search`, the Pi twin.
- **A hang I caused, found and fixed.** My first version of this test ran its cleanup (`stop()`, `h.close()`) after the assertions. The
  assertions failed (the defaults allow web tools, so no card came), and `answerAll`'s `setInterval` then held the node process open.
  The filtered run sat silent for 59 minutes until the orchestrator stopped it. The cleanup is now in `finally`. Every node run since
  used `--test-timeout` and an `alarm` bound (diagnosis only).

**A3: measured, no code change.** Probes in `target/agy7/a3/` (`measure.mjs`, `first.mjs`; not committed, scratch). Run outside the
tool sandbox, where the engine's walk runs, from this session's shell (not launchd):

| measurement | result |
|---|---|
| complete home index, today's code (`listMatching` over `~`, real globs, `homeWalkSkips`, no cap) | **1366 ms, 26 files, not partial**; 0 of them under `~/Library` |
| per folder (`~/Library/*` with Containers/Group Containers each child) | `~/Library/Developer` 985 ms, `~/.cypher` 241 ms, `~/.rustup` 154 ms, everything else < 50 ms; no hits under `~/Library` |
| fresh **agent** dir (`target/agy7/a3/fresh-agent`, PATH with no ripgrep, so Pi downloads it) | first `concretePaths` 2573 ms + first Landstrip run 78 ms = **≈ 2.65 s to the first sandboxed command**; index complete (26 files, not partial) 2326 ms after start; next compile 0 ms; no `**` entry in the profile |
| fresh **engine** dir (`target/agy7/a3/fresh-engine/pi-runtime/agent`, same) | 1995 + 60 ms = **≈ 2.06 s**; index complete 1732 ms after start; no `**` entry |

Round 6's "before" for comparison: the first command 60.15 s (audit), then a partial index with 21 files at the 60 s cap (step 4),
both under the launchd instance `agy-round6`. So:
- `~/Library` is not where time goes: the TCC-guarded folders (`Library/Containers`, `Group Containers`, `Mobile Documents`, …) are
  already skipped by `protected-home.ts`, and the rest of `~/Library` takes about 1 s and holds none of the secrets the scan looks for.
  Pruning more of it buys ~1 s. Not done.
- Giving the walk more time doesn't help either. A complete walk takes 1.4 s, so a 60 s cut means a listing is blocked (an
  unanswered consent prompt under launchd, as `docs/development/scan-and-todo-2.md` found). A longer cap would only wait on that block longer.
- The audit's "`Interrupted system call` under `~/Library/Containers`" was Landstrip expanding the home-wide `**` deny (A3-R, fixed in
  round 6 `4ccd768b`), not the walk.
- So on this Mac, from a normal process, the walk **is** complete within the 3 s first wait. What stays open is the launchd case: which
  listing blocks there. Finding it needs an instance started by `launchctl` (an approval), so it was not run. Step 3 can check it: on a
  fresh agent dir under launchd, see whether `cypher-permissions/home-index.json` has `"partial": true`.
- The trade-off is kept as is: while the index is partial, bash is denied only the secrets already found, file tools refuse by name,
  and there is no home-wide `**` pattern (checked: 0 `**` entries in both fresh profiles).

**A1 on Linux.** The check that was a staged-only test is now one body, `pi-runtime/policy/nested-roots-check.mjs` (test code; packaging
stages only `policy/*.ts`). Two callers use it:
- the staged suite (`extensions/cypher-permissions.staged.test.mjs`), with the stage's policy;
- a new test that needs no stage: `pi-runtime/policy/nested-roots.sandbox.test.mjs`. It uses the source tree's policy and a Landstrip from
  `CYPHER_LANDSTRIP_MODULES` (or `pi-runtime/node_modules`). It skips with no working sandbox. Under `CYPHER_REQUIRE_SANDBOX=1` a
  missing sandbox is a failure.

New CI job `runtime-sandbox-linux` in `.github/workflows/ci.yml` (ubuntu-24.04, 10 min). It installs only `@landstrip/landstrip` at the
version `pi-runtime/package.json` pins (`npm install --no-save --ignore-scripts --prefix $RUNNER_TEMP/landstrip`), then runs the test with
`CYPHER_REQUIRE_SANDBOX=1`. Local runs:
- macOS, new test (outside the tool sandbox): 1 pass, 1 skipped (the "CI requires a sandbox" check, not required locally);
- macOS, staged test via the shared body, against round 6's stage (its `policy/*.ts` `cmp`-equal to HEAD's): 1/1;
- `workflow_policy.py`: verified; actionlint 1.7.12 (checksum-checked, run by hand because `scripts/ci/actionlint.sh` is refused by
  the permission policy for its `rm -rf` trap): clean.

**Risk:** I don't know that Landstrip sandboxes on GitHub's ubuntu-24.04 runner (AppArmor limits unprivileged user namespaces there).
If it can't, the job fails loudly rather than skipping. That would be a finding about Linux, not a flake.

**A13.** `crates/engine/src/session/helper_model.rs`: an Antigravity run's helper (title, progress reading, summary) with no served model
no longer stops at once. When the host has the background model service and the Claude runtime lists models, the service is asked
with the Claude subscription's smallest model, `claude-bridge/<id>` (`smallest_claude_model`: the first small tier, e.g. Haiku, else the
catalogue's last). The service runs it as the Agent SDK's one-off query, which answers only with a signed-in subscription. If it answers
nothing, or there is no Claude runtime or no service, the result is `AGY_UNSERVED` as before. So the title code stops after one try,
`agyUnserved` is set, and Settings → Titles shows the hint. No sign-in flag is read: the engine has none for the Claude runtime, so
"signed in" means "the subscription answered". Cost on a host with the Claude runtime but no sign-in: one failed SDK query per helper
call (titles stop after the first). Docs: `docs/design/runtimes.md` §15.18. Test: `an_agy_helper_falls_back_to_the_smallest_claude_model`.

**N4.** `docs/design/runtimes.md` §16.2: a running agy driver keeps the permission-control setting it started with. Turning control off
mid-chat doesn't loosen that chat (fails closed), and the next driver start refuses.

**A12 (agy footer).** `pi-runtime/agy-driver/driver.ts` `completeMessage` handles the line that ends an answer (`done`, `steered`) when
that answer said or called anything. Before that line it writes `assistantMessageCompleted` with a fresh id and `model: {model, label}`:
the session's model id (bare, as the driver has it) and the name agy's own model list gives it (`modelNames`). That is the Claude
driver's wire, which the engine reads, and step 2's `bdaf27d8` records the `label`. Test: "A12 (round 7): each answer ends with
assistantMessageCompleted…". The Rust agy harness and the engine were not touched or rerun for this (step 2's files).

### Titles wording for step 2

- **Desktop**, Settings → Titles (`crates/ui/src/settings/titles.rs` `agy_unserved_hint`), shown only when `agyUnserved` is true. After A13
  that means no title model **and** no Claude subscription answered:
  > Antigravity chats keep their first message as the title: choose a title model here, or sign in to Claude in Settings → Agents and its smallest model names them.
- **iOS:** no text. iOS has no title-model setting and no hint (round 6 3b).

### Gates

| gate | result |
|---|---|
| `env -i HOME=$HOME PATH=<csa2 node-v24.24.0>/bin:/usr/bin:/bin npm --prefix pi-runtime test` (no install; `pi-runtime/node_modules` = `cp -c -R` of agy-round-6's, lock `cmp`-equal) | **852 tests: 848 pass, 3 fail, 1 skipped**, run inside the tool sandbox. The 3 failures are all in `extensions/cypher-permissions.test.mjs` (risk tiers / `processFacts` / explicit requests: other processes' files). That file is untouched by this step, and rerun **outside** the sandbox it is **116/116**. The sandbox hides other processes. Count vs round 6's 849: +3 A7 rows, +1 A12, −1 (the vector-generated "R4 … code_search (ask)" test no longer exists: the row is `tool` now) |
| `agy-driver/driver.test.mjs` alone (after A12) | 89/89 |
| `agy-driver/agy-tools.test.mjs` (vector ↔ table) | 4/4 |
| `policy/nested-roots.sandbox.test.mjs` (macOS, outside the sandbox) | 1 pass, 1 skipped (not required locally) |
| staged "nested write roots" (shared body) vs round 6's stage | 1/1 |
| other staged suites (round 6's `staged.sh` / `reoverlay.sh`) | **not run**: they live in the agy-round-6 worktree, and this run may not run scripts from outside its own worktree. The rest of the Runtime staged code is unchanged except `agy-driver/driver.ts` (A12) and `policy-host.ts` (A7), which `driver.staged` would exercise |
| `cargo test -p cypher-engine --lib helper_model` / `session::` | 2/2; 97/97 |
| `cargo clippy -p cypher-engine --all-targets --locked -- -D warnings` | clean |
| `cargo fmt -p cypher-engine --check` | clean |
| actionlint 1.7.12 + `scripts/ci/workflow_policy.py` | clean |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |
| `shellcheck.sh` | skipped: refused by the permission policy (`rm -f`) |

### Where this brief was wrong

- **Node 24.24.0** is not at `$HOME/.local/node-v24.24.0` (the plan). It is at
  `cypher-claude-sdk-artifacts-2/target/csa2/node-v24.24.0`. The brief itself already said so.
- **"Measure where it is cut (~/Library, `Interrupted system call` under `~/Library/Containers`)"**: neither holds. `~/Library/Containers` is
  already skipped by the walk. The `Interrupted system call` was Landstrip expanding round 6's home-wide `**` deny (A3-R), not the walk.
  On this Mac the walk is complete in 1.4 s. So both remedies the brief offers ("continue past the 60 s cap", "prune ~/Library") rest on a
  premise the measurement refutes. The cut happens under launchd only, from a blocked listing, and more time doesn't fix a block.
- **A7 "asked once per chat"**: under the default config, Pi's tool gate **allows** web tools without asking. "Like `search_web`" therefore
  means no card at all by default. It is one card per chat only once the owner sets web tools to ask.
- **A13 "a host with a Claude subscription (a signed-in Claude runtime)"**: the engine has no sign-in flag for the Claude runtime. Being
  signed in can only be learnt by trying the subscription, which is what the code does.
- **Shared-worktree ownership:** the A12 driver change step 2 asked for is in `pi-runtime/` (mine). The engine half was already
  step 2's. No overlap.

### Decisions for the owner

1. **A7 default**: `code_search` follows the web setting, which allows by default, so its queries leave the machine with no card. Keep
   that (recommended: it is literally "like `search_web`"), or default the web tools to "ask".
2. **A3 under launchd**: find the listing that blocks there. That takes one approved launchd run with the walk per top-level folder
   (`target/agy7/a3/measure.mjs split`), started by launchd instead of a shell. Then add that folder to the protected table only if it
   can't hold user secrets. Recommendation: do it in step 3's live check.
3. **A13 cost without sign-in**: one failed SDK query per helper call on hosts with the Claude runtime installed but not signed in.
   Recommendation: accept. If not, the engine needs a Claude sign-in probe.

### What step 3 must check live

- An agy chat on an instance with no title model and no Pi provider, but a signed-in Claude subscription. Expect a generated title, and
  no hint in Settings → Titles. Progress readings appear too.
- The agy message footer shows "Gemini 4 Hydrogen" (A12, `3e6facb0` + step 2's `bdaf27d8`).
- `code_search`, if agy offers it: no card by default; with web tools set to ask, one card with "Allow for this chat".
- A3 under launchd: `home-index.json` in a fresh agent dir, partial or not, and how long the first bash takes.
- After the PR: the `Runtime sandbox (Linux)` job passes (A1 on Linux).

### Leftovers

`target/agy7/` (scratch: logs, probes, fresh agent dirs with a downloaded `rg`, actionlint binary). `pi-runtime/node_modules` is a copy
(untracked, ignored). No instances, no simulators started.

## Step 2 — engine, desktop, iOS

Branch `cypher/agy-round-7`, commit only. Ran 2026-12-13, 14:12–15:20 UTC, on the Mac mini.
Model answering: `PI_MODEL=claude-opus-5-5`.
Base `989d7e6e`; step 2's commits are `1e485873`..`a0b31057` plus this report.
Step 1 had not created this file when this section was written, so step 2 created it with the title line. Step 1's section goes above this one.

### Per item

| # | item | status | commits |
|---|---|---|---|
| 1 | A16b default agy model | done, tested | `1e485873` |
| 2 | A16c tier in the group header | done, tested | `1e485873` |
| 3 | A18 slash menu on agy chats | done, tested | `00e90fb0` |
| 4 | A12 display name in the footer | done for Pi and Claude, tested. **agy footers stay empty** (see below) | `bdaf27d8` |
| 5 | N2 subagent pill | done, tested | `0654d0fe` |
| 6 | N3 composer's agy status | done for local changes and chat switches, tested. A change made from another device is still not seen until the next switch | `bdf71858` |
| 7 | N5 "Stopped" mark | done, tested | `5058db00` |
| 8 | N6 wording and colour | colour done. System-prompt text done. Titles text **left as is**: step 1's wording never arrived | `013879f0` |
| 9 | A20 | **not reproduced, not fixed**. Three new rig probes all pass before any change. No product change | `a0b31057` |
| 10 | iOS `SessionWindowTests` under load | already fixed in `4490e7e2`, re-verified under load: 15/15 | — |

Nothing in this step was seen on screen. I started no dev instance: a launchd instance needs `launchctl`, which needs an approval, and the brief forbids touching the owner's instances. So I did not do AGENTS.md's "rebuild and restart the Dev App". Everything below was **tested only**. Step 3 checks it live.

**1 — A16b default agy model.** Every client's default for a runtime is its catalogue's first row (desktop `pickers::pure::default_model`). So the engine now puts the tier's default first. The table is `AGY_DEFAULT_MODELS` in `crates/harness/src/agy/wire.rs`:
- Free tier → `gemini-4-hydrogen`. A tier counts as free when its id is in `AGY_FREE_TIER_IDS = ["free-tier"]`.
- Any other tier → `gemini-4-neon`.
- If agy doesn't list that model, or there is no tier, agy's own order stays.

Test: `crates/harness/tests/agy.rs` `the_tiers_default_model_leads_the_catalogue`. It covers a free tier (object and plain string), the owner's `g1-ultra-tier`, no tier, and a paid tier without Neon.

**2 — A16c tier in the group header.**
- `ListModels` answers with a bare list on the wire, so there is no group object to extend without breaking shipped clients. Instead the group field is a new optional row field, `Model.group_detail` (`groupDetail`). Every agy row carries the tier's name, and clients read the first row that has one.
- agy rows drop the tier from `description` (now none). The picker names the runtime under each row by itself.
- Desktop: the heading reads `model_list_heading(…, group_detail)` → "Antigravity · Google AI Ultra".
- iOS: `ProviderGroup.heading`. The card gets a `SheetLabel` when the group has a detail.
- Shared vector: `protocol/vectors/model-group-headers-v1.json`. Desktop test `pickers::tests::model_group_header_vectors`, iOS test `ModelPickerTests.testGroupHeadersFollowTheSharedCases`.
- Older clients see agy rows without the tier, and with no subtitle beyond the provider.

**3 — A18 slash menu.** The command table gains a class-3 kind, `Run::Absent(reason)`: a command this runtime will never run.
- `table_listing` leaves those rows out, so both clients' menus drop them with no client change.
- Typed in full, the command is still answered with its reason (`route` → `Unavailable`).
- agy cells marked Absent: `/fast` ("Fast mode is for Claude chats"), `/export-html` (Pi only), `/subagent-config` (settings elsewhere).
- `/explain` and `/scripts` stay greyed "Not on Antigravity chats yet".
- Vector `commands-v1.json`: those cells carry `"menu": false`. The "table, Antigravity" listing and the iOS agy render case changed with them, and the `about` text explains the field.
- Tests:
  - engine `commands::tests` 12/12
  - `it turns::commands_table` 6/6 (table vs vector, listings, routes)
  - desktop `slash_menu` 37/37, including `an_antigravity_chats_menu_follows_the_agy_column` (not listed, and not found when typed)
  - iOS `CommandsTableTests.testAnAntigravityChatsMenu`
- Claude chats are unchanged; see decision 1.

**4 — A12 display name in the footer.**
- New optional doc field `AnsweredModel.label`, plus `AnsweredModel::shown()` (the label, else the id).
- The engine fills the label when it records a model on the segment (`run_task.rs`), using `HarnessRegistry::model_label`. That is a cache of the names `ListModels` answered, keyed by exact id and by bare id. A label the harness sends itself is kept.
- Both clients show the label and fall back to the id. That covers the strip text and the substitution tooltip ("Requested X, answered by <label>").
- Old docs and clients are unaffected: the field is skipped when absent, and old readers ignore unknown keys.
- Vector `answered-labels-v1.json`. Tests: desktop `answered_labels_follow_the_shared_cases`, iOS `MessageStripTests.testAnsweredLabelsFollowTheSharedCases`, engine `registry::tests::listed_models_name_the_answering_model`.
- **Gap:** the agy driver never emits `assistantMessageCompleted` with a model. Only `pi-runtime/claude-driver/mapper.ts` does, so agy chats record no answered model at all and their footer stays empty. Fixing that is a driver change in step 1's area. The driver already keeps `modelNames`, so it could send `model: {model, label}` and the engine would keep that label.
- **Second limit:** after an engine restart, a label is recorded only once some client has listed that runtime's models on the host. Until then the footer shows the id.

**5 — N2 subagent pill.**
- New shared rule `cypher_proto::view::subagent_pill`: the glyph shows the most pressing state, and the label names every state present, in the order running, starting, stale, failed, done. Example: "1 failed · 1 done". When everything has finished it reads "N subagent(s)".
- Desktop `subagents::trigger_label` calls it. iOS `SubagentCounts.lead` and `.compact` port it.
- Wording is now the same on both clients: stale reads "stale" (iOS's pill said "unavailable"), and failures read "1 failed" (desktop said "! 1").
- Vector `subagent-pill-v1.json`. Tests: proto `subagent_pill_vectors`, desktop `trigger_label_follows_the_shared_pill_cases` plus the 4 pinned trigger tests (expectations updated to name every state), iOS `SubagentsTests.testThePillFollowsTheSharedCases`.
- The counts come from the shared subagent board, so the rule is the same on every runtime.

**6 — N3 composer's agy status.** No engine push exists for permission settings, so the clients re-read.
- Desktop: a new global, `pickers::AgyControlChanged`. It fires on:
  - a successful Settings → Permissions save
  - a Settings → Antigravity status that changed

  Each composer that has read an agy status re-reads it. A selection change also re-reads once a status was read (`agy_control_reread_wanted`, tested).
- iOS: every `antigravityStatus` read goes through `AppModel.noteAntigravityControl`, so composers follow it. `savePermissionSettings` re-reads the status after a save (test `AntigravityTests.testAFreshAgyStatusReachesTheComposers`).
- From code reading, iOS already re-read on chat open, on foreground, and after its composer's own Permissions sheet. Its window of staleness was smaller than the desktop's.
- **Not covered:** a change made on another device while the desktop composer stays on the same chat. It shows at the next chat switch, picker open or Settings visit.
- The gpui wiring (global → RPC) is not unit-tested: there is no fake engine in the pickers tests. Only the predicate is.

**7 — N5 "Stopped" mark.**
- New shared rule `view::turn_end_mark`: an assistant segment whose status is `aborted` and that has no error part ends with a quiet "Stopped" rule.
- On every runtime a Stop ends `Done{interrupted}`, which `run_task.rs` writes as `aborted`. A recovery note or refused start carries an error part and so gets no mark.
- Desktop: a trailing `RowKind::Worked { label: "Stopped" }`, the work rule's neutral look. It is the segment's last row, so the timestamp strip rides under it.
- iOS: `RowKind.endMark` plus `EndMarkRule` (muted text and hairline).
- Two existing tests had used `aborted` only incidentally; they now use `complete`, keeping their intent: desktop `a_reply_that_ended_thinking_keeps_its_timestamp_on_the_toggle`, iOS `ThoughtFoldTests`/`MessageStripTests`.
- Vector `turn-end-marks-v1.json`. Tests: proto `turn_end_vectors`, desktop `a_stopped_turn_ends_with_the_shared_mark`, iOS `TurnEndMarkTests`.
- From code reading, each harness maps Stop to `Interrupted` (Pi `run.rs`; `claude/session.rs`, which agy shares). Not seen live.

**8 — N6 wording and colour.**
- The Titles hint (`settings/titles.rs`) is now `text_muted`, not `warning_muted`. "Selected model is no longer in the catalog." stays in the warning tone; it is an error state and the brief didn't name it.
- System-prompt help: "…On Claude it follows Claude Code's own prompt, and on Antigravity agy's own, from the chat's start." The agy driver appends it through `session/new` `_meta.antigravity.systemPrompt.append`, so resumed sessions keep what they started with.
- The Titles text waits for step 1's wording.

**9 — A20.**
- New probes in `crates/ui/src/transcript/scroll/tests.rs`:
  - `a_card_under_a_reservation_leaves_the_content_end_in_place`: 300 and 160 px cards, landed or not. The runway gives up exactly the card's height (468 → 168), so the end doesn't move.
  - `a_card_after_the_column_resized_under_a_held_prompt_leaves_it_visible`: the column resized to 700, 500 and 760 px between the send and the card.
  - `a_card_under_a_released_reservation_at_the_bottom_leaves_content_visible`: the hold released by a scroll task, then jumped to the bottom.
- All three **pass on the unchanged product code**. The report's hypothesis (the hold sized from a first-frame viewport) is not supported in these shapes.
- No fail-before test exists, so I made no product change. I would not ship a guess.
- Found on the way: the rig's own-send glide runs on wall time. A probe that only calls `frames(n)` without sleeping never lands the hold, so it sees `held && !positioned` forever. Round 6 3b's A20 probe (`a_tall_card_under_a_held_prompt_leaves_the_history_visible`, its `land_first: false` variants) never exercised a landed hold either. My probes land the hold with `land_hold` or a 16 ms sleep loop.
- Step 3 must catch it live. Capture `own_turn` (runway, held, positioned), `pinned`, `distance_from_bottom` and the column's size at the moment it is blank.

**10 — iOS `SessionWindowTests`.**
- `4490e7e2` is on this branch (`git merge-base --is-ancestor` true).
- Load rig: 10 `perl -e '1 while time < END'` busy loops on 8 cores, simulator `012FC6C7-…` (Xcode 27.2).
- Runs: `-only-testing:CypherTests/SessionWindowTests` with 5 iterations, then 10 iterations: **105/105 tests**. The brief's test `testADocStoreHydratesItsLastFewMessagesParsedOffTheMainThread` passed **15/15**.
- Already fixed in 4490e7e2, re-verified under load 15/15. Whether N7's own failing run went through that loop is still unproven, as 4b said. Nothing else failed under load.

### Gates (HEAD `a0b31057`; this report changes only docs)

| gate | result |
|---|---|
| `cargo fmt --check` | clean |
| `cargo clippy --workspace --all-targets --locked -D warnings` | clean |
| CI headless clippy (`--no-default-features`, the 14 headless crates incl. cypher-doc and cypher-rpc, `--all-targets`) | clean |
| `cargo clippy -p cypher-ui -p cypher --features cypher/dev-capture` | clean |
| CI headless test stage (14 crates, `--features cypher-sync/mock-server`), outside the sandbox for openpty | **65 binaries, 1975 passed, 0 failed**. Among them: engine lib 568, engine `it` 453, proto lib 169, doc lib 161, harness lib 122 + `tests/agy.rs` 16 + `tests/pi.rs` 74, rpc lib 20, and every proto vector suite including the 2 new ones |
| `cargo test -p cypher-ui --lib` | **1398 passed, 0 failed, 1 ignored** |
| iOS `CypherTests`, one full run (`test-without-building`, simulator `012FC6C7-…`, Xcode 27.2; `.xcode-version` pins 27.1, not changed) | **949 tests, 6 skipped, 0 failures** |
| `xcrun swift-format lint --strict -r apps/ios/Cypher apps/ios/CypherTests` | clean |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

Shared rules changed or added: `commands-v1.json` (changed), plus the new `model-group-headers-v1.json`, `subagent-pill-v1.json`, `turn-end-marks-v1.json` and `answered-labels-v1.json`. Every affected module on both clients ran in full: desktop transcript, pickers, subagents and slash menus inside the 1398, and all of iOS in the 949.

### Where this brief was wrong

- **A16c "a group field in `ListModels`"**: `ListModels` has no group level. Its reply is a bare list that shipped clients decode as such. The "group field" can only ride each row.
- **A12 "both clients render it"**: on agy chats there is nothing to render. The agy driver records no answered model, so the footer is empty, not a raw id. The engine side is done; agy needs a driver change in step 1's area. The engine also has no model catalogue at write time. Labels come from what `ListModels` has already answered on that host since the engine started.
- **N3 "engine pushes, or the client re-reads"**: no push channel exists for permission settings. Re-reading on the client cannot see a change made on another device while the composer stays put. The brief also put iOS level with the desktop. Per the code, iOS already re-read on chat open, foreground and its own Permissions sheet.
- **A20 "fix the root, add a test that fails before"**: I couldn't. The root named in the report did not reproduce in the rig in three shapes built around it. Round 6's own probe for the "not landed" shape never landed the hold, so the earlier "probes pass" evidence was weaker than reported.
- **N6 "the orchestrator will forward step 1's Titles wording"**: it had not arrived by 15:15 UTC, so the text is unchanged.
- **Item 10**: as the brief allowed, nothing to fix.

### Decisions for the owner

1. **A18 on Claude chats.** Claude chats still grey `/export-html` and `/subagent-config` ("Pi only" / "settings elsewhere"). By the owner's rule ("hide what can't run"), they would be `Run::Absent` on Claude too. That is a two-cell table change. *Recommendation: yes, the same rule on every runtime.*
2. **A16b tier classes.** "Free" is exactly the id `free-tier` (agy 1.5.25), and every other tier counts as paid. A new free-quota id from agy would default to Neon until it is added to `AGY_FREE_TIER_IDS`. *Recommendation: accept, and add ids as agy names them.*
3. **A12 for agy.** Have the agy driver send `assistantMessageCompleted {model: {model, label}}` per message. It knows the session model and its name. *Recommendation: yes, in step 1 or the next round.*

### What step 3 must check live

- Picker (desktop): the Antigravity heading reads "Antigravity · Google AI Ultra", and the rows carry no tier. A new agy draft defaults to Gemini 4 **Neon** on this Ultra account. iOS picker (if the phone leg runs): a "Antigravity · Google AI Ultra" label over the agy card.
- `/` on an agy chat: no `/fast`, `/export-html` or `/subagent-config`; `/explain` and `/scripts` greyed "Not on Antigravity chats yet". Typing `/fast` and sending answers with the reason.
- Message strip on a Claude chat: "Claude Opus 5.5" rather than `claude-opus-5-5`. This only works after the picker has listed models since the engine started. On agy: still empty (expected, see A12).
- Subagent pill after one failed and one finished background run: "✕ 1 failed · 1 done".
- Stop mid-answer on agy and on Claude (and on Pi if a provider exists): the turn ends with a "Stopped" rule. A restart's recovery note shows no extra mark.
- N3: with an agy chat's composer open, turn permission control off in Settings → Permissions. The composer's control line and dim Send should appear without opening the picker. Then switch chats and back.
- N6: the Titles hint is grey, not orange. The system-prompt help mentions Antigravity. Apply step 1's Titles wording if step 1 changed it.
- A20: the round-6 repro (a freshly focused agy tab, send, then a sensitive-read card). If it is still blank, capture the scroll state listed under item 9.

### Leftovers

- Simulator `agy7s2` `012FC6C7-2CC0-455C-B347-77DFA71B104A`: deleted.
- Untracked scratch: `target/agy7s2/` (iOS build products `dd/`, logs, `.xcresult` bundles, helper scripts).
