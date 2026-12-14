# agy round 6: final report (step 4 of 4)

Owner's goal: "agy 继续做，直到完善 agy 的体验" (keep going until the Antigravity runtime feels finished).
Branch `cypher/agy-round-6`, commit only, never pushed. Step 4 ran 2026-12-13, 12:57–14:10 UTC, on the Mac mini.
Model answering in step 4: `PI_MODEL=claude-opus-5-5` (steps 2, 3a and 3b record the same).

The steps, each with its own report:

| step | what | report |
|---|---|---|
| 1 | merge of round 5a + main 585199ac (Pi Runtime 1.10.0.1, Node 24.24.0, Landstrip 0.23) | `docs/development/agy-round-6-merge.md` |
| 2 | live audit, findings A1–A21 | `docs/development/agy-round-6-audit.md` (top half) |
| 3a / 3b | fixes: Runtime (3a), engine + desktop + iOS (3b) | the two "Fixes" sections at the end of the audit report |
| 4 | rebuild, live re-check, three more fixes, final gates, this report | this file |

Screenshots of step 4 are `docs/development/agy-round-6/s4-*.png` (1200 px wide). The audit's are the other files in that folder.

## What changed in round 6 (all steps)

**Shared policy and sandbox (`pi-runtime/policy/`, every runtime: Pi, Claude, agy)**
- A1 (`8babb8d1`, `7c549384`): an "inspection" whose command line writes a file (a redirection into anything but a device)
  never runs outside the sandbox on its own. Escalated, it goes to review and then the owner's card. Landstrip 0.23 reads a
  deny *pattern* as a whole denied subtree, so Cypher's ancestor "anchor" patterns refused everything beside a project nested
  in `/private/tmp`. They are gone, and a write root nested in another is folded into it.
- A2 (`8babb8d1`): open network mode allows the name-resolution socket (`/private/var/run/mDNSResponder` on macOS), so
  `curl https://example.com` resolves. Filtered mode leaves it out (the proxy resolves).
- A3 (`62747fc2`): the first compile waits at most 3 s for the home index. A walk cut by its timeout is stored `partial`
  and redone. The walk skips `.git/objects`, `target/{debug,release}` and `DerivedData`.
- **A3 follow-up, step 4 (`4ccd768b`)**: step 3a also stood in for a missing or partial index with home-wide deny globs
  (`/Users/<me>/**/.env` and 16 more). **Landstrip expands such a glob by walking the home at every launch.** On this Mac the
  home walk never finishes in 60 s, so the index is always partial, and every sandboxed command paid for that walk. Live, a
  Claude chat's `curl -m 8` sat in `landstrip run` for 4 m 49 s with no child process (`s4-04-a3-regression-claude-hang.png`).
  The probe `target/agy6/a3/glob-probe.sh` timed `/usr/bin/true`: 0.53 s with no glob, 30.6 s with the single `<home>/**/.env`
  pattern, and the full set failed after 28 s (`PolicyIoFailed … Interrupted system call` under `~/Library/Containers`).
  Fix: the profile never carries a home-wide `**` pattern. A missing or partial index contributes the files it has (the
  coverage before round 6), and the 3 s first wait, the `partial` flag and the pruning stay.
- Shared subagent tool, step 4 (`68444a1f`): a call that fails (unknown agent, refused launch, failed or errored run,
  deadlock, shutting down) now returns `isError: true`. Before, it returned plain text, so the chip showed a green ✓ on Pi,
  Claude and agy alike. Pi honours the flag too (`pi-agent-core` `agent-loop.js` reads `result.isError === true`).

**agy driver (`pi-runtime/agy-driver/`)**
- A6 (`96bcb8cc`): the 3-minute MCP cap is in the bash and subagent tool descriptions and in the prompt note (one constant, `AGY_MCP_CALL_CAP_MS`).
- A7, step 4 (`88c02e42`): `read_terminal` is denied with the shell pointer (it was asked on every call). The vector
  `protocol/vectors/agy-acp-v1.json` changed its `policy` word with the row. `code_search` still asks (owner decision below).
- A9 (`df4d8a61`): after the owner's Stop, the next prompt tells agy that the stopped request is cancelled, once.
- A10 (`5bc7dcf3`): one steer crosses per model call, and the turn's result keeps the answers apart.
- A11 (`de1c84bd`): with no reviewing model configured, the cause is `none`, not "the reviewing model returned an error".
- A12 (`c49c8538`): the card's "Requested by" shows agy's model name (`Antigravity · Gemini 4 Hydrogen`).
- A14a (`5e3598d6`): a backgrounded Cypher subagent call carries `async: true` in its chip input.
- A19, A21b (`96bcb8cc`): the pointers say image generation is `generate_image` (not "turned off") and name Routines. Hook
  denials are framed as Cypher's decision, not as plumbing.

**Engine / doc fold (`crates/doc`, `crates/engine`)**
- A4 (`292f59b1`): a `Done{error}` that repeats the segment's last Error part adds nothing, so one card per refused start
  (every runtime; iOS renders the doc's parts, so this is the twin fix).
- A13 (`32fafe7b`): an agy title with no served model is tried once, never retried. The host keeps `agyUnserved` in memory
  and returns it with `GetTitleModelSettings`.

**Desktop (`crates/ui`)**
- A5, A16a, A17 (`2ec56678`): Send dims while the agy host can't start. Browsing a rail tab in a draft keeps the draft's
  pick. Agents subtitle and system-prompt wording are runtime-neutral, the permission-control row is always present, and a
  revisit shows the last account state.
- A14b, A15, A21a, A14c (`9a709e57`, `e8bad409`): the shared run-summary rule (denied counts only as denied; a blocked-then-
  escalated call keeps "blocked"). The count is singular ("1 subagent"). Chip details are cut in the middle (as on iOS).
  A returned background launch reads "Started".
- A13 hint in Settings → Agents → Automatic titles. A16c (`3d51a0c1`): model rows name the tier by agy's own name.

**iOS (`apps/ios`)**
- A8 (`acbb9603`, `e3cc4627`, `c1d6917b`): read-only avatar menu → Antigravity page from `GetAntigravityStatus`.
- A5 (`3955d888`): Send stays off while the agy host can't start. A14a/A14b/A21a/A14c through the same vectors as desktop.

**Shared vectors (`protocol/vectors/`)**
- New: `tool-summary-v1.json` (run-summary outcomes, background "Started"), `agy-status-lines-v1.json` (Antigravity status wording).
- Changed: `tool-display-v1.json` (subagent group words), `agy-acp-v1.json` (`read_terminal` → `deny`, step 4).

Step 4's own files: `pi-runtime/agy-driver/policy-host.ts`, `protocol/vectors/agy-acp-v1.json`, `pi-runtime/policy/core.ts`,
`pi-runtime/policy/sandbox.ts`, `pi-runtime/policy/discover.ts`, `pi-runtime/policy/discover-walk.test.mjs`,
`pi-runtime/tools/subagent.ts`, `pi-runtime/claude-driver/phase2b.test.mjs`, this report and `docs/development/agy-round-6/s4-*.png`.
Round 6 in all: 89 files, +2292/−198 from `1c9ca043` before this report.

### Step 4's fixes: fail-before / pass-after

| fix | test | fail-before | after |
|---|---|---|---|
| A7 `read_terminal` deny | `agy-driver/agy-tools.test.mjs` (the table must match the vector's `policy` word) | vector changed, HEAD's `policy-host.ts` swapped in: `AssertionError: read_terminal` | agy-tools + driver tests 90/90 |
| A3 follow-up | `policy/discover-walk.test.mjs` "A3: the first compile does not wait out the home walk, takes the files a cut walk found, and never asks Landstrip to walk the home" | HEAD's `core.ts`/`sandbox.ts`/`discover.ts` swapped in (then restored, `cmp` clean): FAILED "denyRead: no pattern Landstrip would have to walk at each launch" | 5/5 in the file; live: a fresh agy chat's first turn (bash + read + subagents) took 24 s; Claude's curl turn 10 s |
| subagent `isError` | `claude-driver/phase2b.test.mjs` (unknown agent and a refused bare model id must fail the call) | FAILED "an unknown agent fails the call" (run before the fix) | 8/8; live: "Ran 2 subagents · 1 failed", red ✕ (`s4-09-…`) |

## Findings: final status

**seen** = seen fixed on screen in step 4 (screenshot). **tested** = covered by tests only. **open** = not fixed.

| id | sev | final status | evidence / note |
|---|---|---|---|
| A1 escalated redirect ran outside with no card | P1 | **seen** (agy and Claude) | agy: escalation card, Deny → nothing written (`s4-02-a1-agy-escalation-card.png`, `s4-03-a1-agy-denied.png`). Claude: went to review, shown "Outside the sandbox · once" (the reviewing model approved it; `s4-05-claude-a1-a2.png`). Nested-root folding is **proven on macOS only**. |
| A2 DNS in the sandbox | P1 | **seen** (agy and Claude) | HTTP 200 by name on both (`s4-05-…`, `s4-06-…`). Not re-run on a Pi chat (no Pi provider on this instance). |
| A3 first compile 60 s | P2 | **seen** (after step 4's follow-up) | Fresh agy driver: whole first turn 24 s. `home-index.json` was written `"partial": true` (21 files): the flag works and the walk is still cut at 60 s on this home. Not tried on a fresh engine dir. |
| A3-R (new) home-wide globs made every sandboxed command walk the home | **P1** | **fixed in step 4, seen** | `4ccd768b`; regression screenshot `s4-04-a3-regression-claude-hang.png`. |
| A4 two Error cards | P2 | **seen** | One Error card + "Run failed" (`s4-15-a4-one-card.png`). Reproduced by turning control off behind a stale composer (see N4). |
| A5 Send allowed with control off | P3 | **seen** (desktop) | Dim Send + control line (`s4-14-a5-send-dim.png`), but only once the status was refreshed (N4). iOS: tested only. |
| A6 3-minute cap not told | P2 | tested | Not re-run live (a 3-minute turn). |
| A7 `code_search`/`read_terminal` ask every call | P2 | `read_terminal` **tested** (step 4); `code_search` **open** (owner decision) | agy 1.5.25 did not offer either tool to Hydrogen in step 2. |
| A8 no iOS agy settings | P2 | tested | iOS live leg not run (see "Not covered"). 3b's `AntigravitySettingsTests` 4/4 and the full CypherTests run (942/0). |
| A9 stopped request answered later | P2 | **seen** | After Stop mid-story, "What is 2+2?" got only "Four." (`s4-07-a9-after-stop.png`). |
| A10 steers glued | P2 | **partly**: answers kept apart, bubbles still stacked | Two steers 2.5 s after start: English 1–5 and French 1–5 are now two lists, but both Steer bubbles sit together above both answers (`s4-08-a10-steers.png`). agy took both queued prompts in one model call, which 3a named as the case it can't split. |
| A11 "reviewing model returned an error" | P2 | **seen** | "Automatic review unavailable (no working reviewing model is configured)" (`s4-02-…`). |
| A12 raw model id | P3 | card **seen**; footer **open** | Card: "Antigravity · Gemini 4 Hydrogen". The message footer still shows the raw id (`claude-opus-5-5` on Claude chats; agy footers show none). The footer is the doc's `AnsweredModel.model` (an id by design) on both clients, with no model catalogue in reach, so not "small": listed below. |
| A13 agy titles fail silently | P2 | **seen** (hint) | "Antigravity chats keep their first message as the title: no model serves their titles until you choose one here." (`s4-11-a13-titles-hint.png`). Routing is an owner decision. |
| A14a background subagent ✓ at start | P3 | **seen** | agy chip "Started" (`s4-09-a14a-started-failed-chip.png`). |
| A14b "1 subagents" | P3 | **seen** | "✓ 1 subagent" pill (`s4-16-a20-blank.png`). |
| A14c blocked-then-escalated header | P3 | **seen** | "Ran 1 command · read 1 file · 3 thoughts · 1 outside the sandbox · 1 blocked" on the audit's chat after the restart (`s4-01-resume-after-restart.png`). |
| A15 Read chip loses the file name | P3 | **seen** | `/private/tmp/…hpad/agy-round6-project/calc.py` (`s4-06-…`). |
| A16a browsing the rail switches the draft | P3 | **seen** | Still Gemini 4 Hydrogen after browsing the Claude tab (`s4-13-a16a-after-browse.png`). |
| A16b default Neon | P3 | open (owner decision) | |
| A16c raw tier id | P3 | **seen** (rows); group header **open** (decision) | "Antigravity · Google AI Ultra" (`s4-12-a16c-picker.png`). |
| A17 Settings → Agents wording | P3 | **seen** | Subtitle, system prompt, permission-control row, no "Not checked" on revisit (`s4-10-a17-settings-agents.png`). |
| A18 slash menu | P3 | open (owner decision) | |
| A19 image/schedule wording | P3 | **seen** | "…this model does not offer `generate_image` directly" / "Cypher's Routines feature" (`s4-18-a19-wording.png`). |
| A20 blank transcript behind a card | P3 | **open, narrowed** | Reproduced in a freshly focused tab ("agy long command", never focused since the restart): blank above the card (`s4-16-a20-blank.png`). Scrolling up 300 px shows the history and the new prompt right there (`s4-17-a20-scrolled-up.png`). So it is the scroll position (the view parked in the runway past the content's end), not a render blank. That fits 3b's hypothesis (the own-send hold sized from a first-frame viewport). Not fixed. |
| A21a denied counted as read | P3 | **seen** | "1 denied" alone (`s4-03-…`); "1 thought · 1 denied" on the audit's chat. |
| A21b hook plumbing in the model's words | P3 | **seen** | "The escalated command was denied by the user" (`s4-03-…`), no "pre-tool hook". |
| N1 (new) failed subagent call shows ✓ | P2 | **fixed in step 4, seen** | `68444a1f`. Shared: Pi, Claude and agy. |
| N2 (new) subagent pill says only "✕ 1 failed" | P3 | open | After one failed and one finished background run, the pill shows just "1 failed" (`s4-09-…`). |
| N3 (new) composer's agy status is stale | P3 | open | After permission control is turned off (or on) elsewhere, the composer keeps the old line/Send state until the status is fetched again (opening the model picker did it). This is the window in which A4 can still be reached. |
| N4 (new) a live agy driver keeps its start-time snapshot of permission control | — | by design, noted | Turning control off mid-chat does not loosen a running agy chat (`chatPermissions({enabled})` is read at driver start). It fails closed, and a new driver refuses (A4). Worth one line in the docs. |
| N5 (new) no "Stopped" mark after Stop | P3 | open (shared) | On agy and on Claude, a stopped turn ends without a "Stopped" word (`s4-07-…`). |
| N7 (new, not agy) iOS `SessionWindowTests` load-only timeout | P2 (flaky test = product race) | **fixed in step 4b, tested** | `4490e7e2`. A product livelock in `SessionStore.project()`: a projection that started during the outline read started another read on landing, over and over. Reproduced deterministically by `testAProjectionThatStartedDuringTheOutlineReadLeavesItToThatRead` (99 reads → 1). See "N7 investigation (step 4b)". |
| N6 (new) wording leftovers | P3 | open | The system-prompt help text says "Pi appends… On Claude…" with no word on agy. The Titles hint is drawn in orange text (owner's rule: colour at most as a small dot). |

Totals: P1 2 + 1 new, all seen fixed. P2: 9 audit + 1 new. Of those, seen fixed: A3, A4, A9, A11, A13 (hint), N1; tested only:
A6, A7 (`read_terminal`), A8; partly: A10. P3: 10 audit + 5 new. A20 and the decisions stay open.

## Resume after an app + engine restart (step 2 could not run it)

The instance was stopped (`dev-instance.sh stop all`) and bootstrapped again from launchd at 13:00 UTC. All four chats
reopened with their history and headers (`s4-01-resume-after-restart.png`). The audit's agy chat "agy6 3a live" took a new
prompt and ran it on a new driver (the A1 card, `s4-02-…`). "Claude reference" continued too. **Seen working.**

## Gates

Step 4 changed only Runtime files and one vector's `policy` word (no Rust, Swift or UI code). So the Runtime gates were
rerun at step 4's heads, plus the Rust tests that read the changed vector. The rest stand as step 3 ran them.

| gate | sha | result |
|---|---|---|
| `env -i HOME=$HOME PATH=$HOME/.local/node-v24.19.0/bin:… npm test` (no install) | `68444a1f` (code; this report changes only docs) | **849 tests, 848 pass, 0 fail, 1 skipped**. (3a: 850. One vector-generated test, "R4 real policy: read_terminal (ask)…", no longer exists because the row is now `deny`. `agy-tools.test.mjs` covers the deny row and its pointer.) |
| staged: the 17 `test:staged` suites + `agy-driver/driver.staged` + `agy-driver/bash.staged`, against `target/agy6/stage` re-overlaid with HEAD's Runtime files (`cmp` clean), outside the sandbox | `68444a1f` | **70 tests, 70 pass, 0 fail** |
| `cargo test -p cypher-proto --test antigravity_decode -p cypher-doc --test agy_old_client_decode` (readers of `agy-acp-v1.json`) | `68444a1f` | 2 + 6 passed, 0 failed |
| `cargo test -p cypher-harness --test agy` (fake agy over the vector) | `68444a1f` | 15 passed, 0 failed |
| iOS `CypherTests`, one full run, simulator `agy-round6-audit` `DA0A00D4-…` (Xcode 27.2) | `68444a1f` | **943 tests, 6 skipped, 1 failure**: `SessionWindowTests.testADocStoreHydratesItsLastFewMessagesParsedOffTheMainThread` timed out (30 s) at `SessionWindowTests.swift:137`, the last `until { store.earlierRounds.count == 118 }` after `releaseWindow()`. Rerun alone (`-only-testing:CypherTests/SessionWindowTests`, same build): 6/6 pass in 0.79 s. **Not a round-6 change**: no round-6 step touched `apps/ios/Cypher/Sync/` or that test. It looks like a load-dependent race in `SessionStore`'s window/outline projection. Unproven guess: after the release, the outline that a late page read left behind is not extended back to 118 rounds. Root cause not pinned in step 4; **open**, listed for its own fix (no retry, no longer wait). 3b's full run at `e8bad409` was 942/0. |
| `python3 scripts/tests/check-doc-links.py` | this report's commit | verified |
| proto/doc/harness lib, engine lib + `it`, cypher-ui lib, clippy (workspace, dev-capture, CI headless), `cargo fmt --check`, swift-format | step 3b's heads (`c1d6917b` / `e8bad409`, counts in the audit report) | **not rerun** in step 4: no Rust/Swift file changed since. Engine `it` 453/0, cypher-ui 1390/0, iOS 942/0 at those heads. |
| `cargo test -p cypher-sync --lib` | — | **not run** in round 6 (nothing in cypher-sync changed). |
| iOS `AntigravityTests` (reads `agy-acp-v1.json`'s `requests`, not `policy`) | — | not rerun: the only vector change is a `policy` word that no Swift test reads. |

## Not covered, and why

- **iOS live leg:** not run. This instance has no Edge (no `CYPHER_DEV_EDGE_URL`). The phone leg needs a local wrangler
  Edge, the instance restarted with that URL (a plist change), a token file, and the UI-test rig built for testing
  (`docs/development/antigravity-phone-leg.md`). That is well past the 30-minute box, and the desktop instance's state was
  at stake. iOS rests on 3b's tests (942/0 full run; `AntigravitySettingsTests`, `ComposerSendGateTests`,
  `ToolSummaryTests`). Step 4 changed no iOS code. The simulator was shut down at the end.
- A6 (a 3-minute call), A3 on a fresh **engine** dir, `code_search` (not offered by agy 1.5.25), a Pi chat (no Pi provider here).
- Rig note: after the launchd restart the window came up at 1320×880 logical. The rig's coordinates assume 1200×800, so
  clicks and typing first landed in the wrong place; `size 1200 800` fixed it. Typing into an existing chat then worked.

## Where the brief was wrong (all steps)

Step 4:
- **"A3 fixed (3a)"**: 3a's fallback for a partial index (home-wide deny globs) made every sandboxed command walk the home
  inside Landstrip. On this Mac the index is always partial, so the fix turned a one-time 60 s wait into 30 s or more (or a
  hang) on **every** command, on every runtime. 3a's live check missed it because its index was an old, complete one.
- **"A12 footer … if the fix is small"**: it isn't. The footer is the doc's `AnsweredModel.model`, an id by design on both
  clients, and neither transcript builder has the model catalogue.
- **"A4: reproduce on a chat whose host turns control off after the line was read"**: an existing agy chat does not refuse.
  Its driver keeps the start-time setting (N4). A4 needs a **new** chat (a new driver) sent from a stale composer.
- **"start the iOS leg while the desktop build runs"**: the desktop build took 1 m 18 s (warm). The phone leg needs an Edge
  this instance doesn't have (above).

Collected from earlier steps (details in their reports):
- Step 1: node_modules for the new lock could not come from round 5c; packaging needs Node 24.24.0, not 24.19.0; the
  expected conflicts were elsewhere (the todo chip label, one `PermissionsInit` field).
- Step 2: the owner's agy account reports **Google AI Ultra**, not a free tier. Fresh defaults (`assisted`, no judge)
  produce A11 on every card. The "two Error cards" were not steer-related. `dev-instance.sh capture` can't write to
  `target/` (a copy is used).
- Step 3a: `code_search` is a remote (Piper) search per the repo's vector, not a local grep. Landstrip has no DNS option
  (only the socket helps). A1's deny came from Landstrip 0.23 reading anchor patterns as subtrees. A11's judge returned
  nothing rather than throwing. A14a: the clients read the call's `async` input, not its result.
- Step 3b: nothing relativises Claude's `file_path` (A15 was the cut, not the path). iOS has no event fold (A4). Claude
  also appends the system prompt (A17). "Open Permissions" already existed (A5). iOS has no title-model setting (A13).

## Decisions for the owner (each with a recommendation)

1. **A7 `code_search`**: keep asking on every call (queries leave the machine), or make it a tool-gate row like
   `search_web` (asked once per chat). *Recommendation: tool gate, as a web tool.*
2. **A3 trade-off (changed by step 4)**: while the home index is missing or partial, bash is denied only the home
   secrets the walk has already found. File tools still refuse by name everywhere. On this Mac the walk never completes in
   60 s, so this is the steady state. *Recommendation: accept (it is the pre-round-6 coverage, with no wait). Make the walk
   finish next: give it more time in the background, or prune `~/Library` (where it is cut) instead of a deny-by-glob.*
3. **A1 on Linux**: nested-root folding is proven on macOS only. *Recommendation: run the staged "nested write roots"
   test on a Linux CI job before release.*
4. **A13 routing**: agy chats get no generated titles, readings or summaries until a title model is set. *Recommendation:
   with no title model and a Claude subscription on the host, let the background model service use its smallest Claude
   model; keep the hint otherwise.*
5. **A16b default agy model** (Neon; Hydrogen is the cheap one). *Recommendation: Hydrogen on a free tier, Neon on paid
   tiers (the probe knows the tier; this account reports Ultra).*
6. **A16c tier once, in the agy group header**: needs a group field in `ListModels` on both clients. *Recommendation: yes,
   then drop it from the rows.*
7. **A18 slash menu on agy chats**: *Recommendation: hide commands agy can't run; grey only those that will come.*
8. **iOS remote agy actions** (enable, plugin connect, sign in/out). *Recommendation: keep sign-in on the computer; offer
   enable and plugin connect remotely later if wanted.*
9. **A12 footer names**: show display names in the message footer. *Recommendation: yes, by recording the display name
   next to the id in `AnsweredModel` (doc field, both clients read it), not by a catalogue lookup at render time.*
10. **A10 when agy answers several steers in one call**: accept (answers are kept apart), or send steers one prompt at a
    time (hold the second until the first is answered). *Recommendation: accept for now.*

## Ship order

1. After main's pending **0.4.13 / Runtime 1.10.0.1** release.
2. **Runtime** first: bump `pi-runtime/release.json` above 1.10.0.1 **at release time, not now**. It carries the
   policy fixes (A1, A2, A3 and its follow-up), the agy driver fixes and the subagent `isError` fix. A1's nested-root
   folding needs the Linux check (decision 3) before release.
3. **Desktop** (A4 fold, A5, A13, A14–A17, A21a), then an **iOS** build (A8, A5, the shared vectors). There is no iOS
   min-version gate.
4. The agy plugin stays at `MIN_PLUGIN_VERSION` 1.0.2.

## The instance `agy-round6` (left running)

- Running under launchd, label `dev.cypher.agy-round6`, plist `target/agy-round6/dev.cypher.agy-round6.plist`
  (ProcessType Interactive, RunAtLoad, KeepAlive false, AbandonProcessGroup true; checked).
- App and engine built from `6a5672c9`. No app code changed after that; step 4 changed only Runtime files. The Runtime
  stage `target/agy6/stage` is re-overlaid with `68444a1f`'s files (`cmp` clean). **Chats started after 13:20 UTC use
  the final Runtime code.** Drivers of chats that were already running keep what they loaded until the next restart.
- Open it: it is the Cypher development window on the Mac mini's screen that this launchd label started (the dev UI of
  `CYPHER_DEV_INSTANCE=agy-round6`; its window title was not checked). If it is gone, restart it:
  `CYPHER_DEV_INSTANCE=agy-round6 target/agy-round6/dev-instance.sh stop all`, then
  `launchctl bootout gui/501/dev.cypher.agy-round6` and `launchctl bootstrap gui/501 target/agy-round6/dev.cypher.agy-round6.plist`.
  Rebuild first with `target/agy-round6/build-app.sh` and re-overlay with `target/agy6/reoverlay.sh <abs stage path>`.
  (Its `< <(find …)` loop fails in the sandbox with "ambiguous redirect", which prints "stage matches HEAD" without
  checking. Use an absolute path and check with `cmp` yourself, as step 4 did.) The window is 1200×800 logical (set with
  the capture driver's `size 1200 800`).
- State: permission control **on** (approvals `assisted`, no judge model), Antigravity enabled, space `agy-round6-space`.
  New chats from step 4: "step4 Claude", "step4 agy", "step4 agy 2", "step4 A4", "Say hello in three words.".
- About 12 agy turns (Gemini 4 Hydrogen only; no credits or paid models enabled) and 2 Claude turns were used in step 4.

## Leftovers

- Simulator `agy-round6-audit` `DA0A00D4-4F9C-47AA-A13A-BAAF5A5100DF`: shut down, **not deleted** (delete:
  `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer xcrun simctl delete DA0A00D4-4F9C-47AA-A13A-BAAF5A5100DF`).
- Stray files: `/private/tmp/agy6-esc-claude.txt` (Claude's escalated `date >` that the reviewing model approved, step 4).
  The audit's `…/scratchpad/outside/stamp*.txt`, `/private/tmp/agy6-probe.txt` and `$TMPDIR/agy6-probe.txt` remain.
- Data dirs: `~/.cypher-development/local-engine-agy-round6` and `local-ui-agy-round6` (this instance).
- Untracked helpers: `target/agy6/` (stage, probes `a1/`, `a3/glob-probe.sh`, logs) and `target/agy-round6/` (rig, shots).

### N7 investigation (step 4b)

**Cause (proven): a livelock in `SessionStore.project()` (`apps/ios/Cypher/Sync/SessionStore.swift`), not a test bug.**
A projection captures the outline when it starts, or `nil` while `readOutline` is on its way. A projection that
captured `nil` returns no rounds. On landing it still started another `readOutline` if none was running, and only then
ran its own trailing re-run (`projectPending`). If the earlier read had landed meanwhile (its `project()` call is what
set `projectPending`), the new read started, the re-run started while that read was on its way, captured `nil` again,
landed after the read (a no-op read is faster than a window read), and started yet another read. `earlierRounds` is set
only by a projection that captured an outline, so it never caught up until a read happened to land late. The
artifacts read (`readArtifacts`) had the same loop. This matches N7's symptom: entries
back to 5 after `releaseWindow()`, `earlierRounds` never back to 118 in 30 s.

**Proof.** Test hook `projectionPause` (each projection's background read takes at least this long) and counter
`outlineReads`. New test `testAProjectionThatStartedDuringTheOutlineReadLeavesItToThatRead`: hydrate, jump to round 6,
set a 150 ms pause, release twice (the second queues the re-run behind the release's projection), and expect one outline
read. Before the fix (product code otherwise unchanged): **failed, 99 outline reads, 17.1 s before the rounds landed**
(`target/agy6/n7/before2.log`; an earlier run without the counter passed in 3.5 s instead of ~0.1 s,
`target/agy6/n7/before.log`).

**Fix.** Only a projection that captured an outline (or artifacts outline) starts a read when it lands. One that captured
`nil` leaves it to the read on its way: that read calls `project()` when it lands, so either this projection's trailing
re-run or a new one picks up the fresh outline. Commit `4490e7e2`.

Not proven: that N7's own failing run went through this exact loop. Its log has only the timeout. This loop is the only
path found that leaves `earlierRounds` short with the window back at the tail. What triggered the overlap there (an
artifacts read landing, or a doc update, during the release's projection) is inferred, not observed.

| Run (simulator `DA0A00D4-…`, Xcode 27.2) | Commit | Result |
|---|---|---|
| `SessionWindowTests` with the new test, before the fix | hook only | 6 pass, **1 failure** (99 reads) |
| `SessionWindowTests` `-test-iterations 10` | `4490e7e2` | **70/70** |
| same, with 10 busy-loop processes on 8 cores | `4490e7e2` | **70/70** |
| `CypherTests`, one full run | `4490e7e2` | **944 tests, 6 skipped, 0 failures** |
| `xcrun swift-format lint --strict` on the two changed files | `4490e7e2` | clean |
