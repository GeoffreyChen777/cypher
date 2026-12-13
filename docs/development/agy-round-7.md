# agy round 7

## Final (step 3)

Branch `cypher/agy-round-7`, commit only. Ran 2026-12-13, 15:24 UTC onwards, on the Mac mini. Model answering:
`PI_MODEL=claude-opus-5-5`. Base `13add1e2` (step 1's last commit). Step 3's commits: `97788cb4` (A3 root cause under launchd),
`e94aead0` (Titles wording), `2c60fd71` (iOS Settings → Antigravity row), plus this report (`c270055c` first version, then this one).

### Changes by area (step 3)

| area | change | files | tests |
|---|---|---|---|
| Runtime policy | A3: consent folders probed before a home walk (child-process `ls`, 1 s), the unanswered ones left out and named; three media/Photos libraries never walked | `pi-runtime/policy/discover.ts`, `pi-runtime/policy/protected-home.ts` | `policy/discover-walk.test.mjs` +2 (one fails before), `policy/protected-home.test.mjs` updated |
| desktop | Titles hint wording (step 1's text) | `crates/ui/src/settings/titles.rs` | `the_row_says_when_agy_titles_find_no_model` pins the sentence |
| iOS | Settings → Antigravity: permission-control sentence under its title | `apps/ios/Cypher/Home/AntigravitySettingsView.swift` | layout only, seen on screen (`p11-agy-settings-fixed.png`); full CypherTests below |
| docs | this section, 19 screenshots | `docs/development/agy-round-7.md`, `docs/development/agy-round-7/` | doc links |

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
A9 (a stopped request answered later): after the stopped story on agy, "What is 2+2?" got only "4" (`r7-22-a9.png`).

### Seen live (iPhone, simulator `agy7s3`, CypherDev on the local Edge)

The rig's own app launch timed out on this loaded Mac ("does not have a process ID", 3 min lost), so every phone pass used the
rig's attach mode (`ATTACH=1 target/agy-round7/rig.sh`, the app started once with `simctl launch`).

| item | seen | screenshot |
|---|---|---|
| Permission card on the phone | the agy sensitive-read card raised on the desktop: "Read credentials file `.env`", Requested by "Antigravity · Gemini 4 Hydrogen", Target "`.env` · Claude Code scratch folder"; Allow once / Allow for this chat / Deny / Deny and stop; the transcript row reads "Permission · Awaiting your answer…" | `p05-chat.png` |
| Deny from the phone (A21a/b) | the turn goes on: "1 denied", and the model says "Reading `.env` was not allowed (the request was declined)", no hook plumbing in its words | `p06-denied.png` |
| A12 on iPhone | agy answers' footers read "Gemini 4 Hydrogen" | `p06-denied.png` |
| A16b/A16c on iPhone | model sheet, Antigravity tab: "ANTIGRAVITY · GOOGLE AI ULTRA", Gemini 4 Neon first | `p08-picker.png` |
| A8 on iPhone | Settings → Antigravity (account menu): read-only rows (On, App 1.5.25, plugin Connected, Account, Permission control, Check sign-in) and "Change it there, in Settings → Agents" | `p10-agy-settings.png` |
| A13 on iPhone | the session list shows the generated title "Average Function Implementation Lo…" | `p01-home.png` |
| Needs you on the phone | a new agy chat waiting on a sensitive-read card: the list header reads "1 needs input · 2 done", and the chat sits under "Now" with a neutral dot | `p12-needs-you.png` |

**Not seen on the phone:** A5 (dim Send with control off) on iOS; A18 and N2/N5 on iOS. The card in "Needs you check" was left pending
for the owner to see (its agy turn waits on it).

**Rig trouble, not a product finding as far as I can tell:** the local Edge (`wrangler dev`, apps/edge's pinned wrangler) died twice
with an empty `✘ [ERROR]` and nothing in its debug log: at 15:47 (about when the first rig run launched the app) and at 16:03, about
40 s after the engine and the phone reconnected to a fresh one. The engine then logs `registry dial failed … Connection refused`, and
the phone shows "Connection timed out · Retry". A wrangler started **outside** the tool sandbox listened but never answered (curl
timed out with no request line), so that is not a fix either. The third start (inside the sandbox, 16:04) stayed up for the rest of the
run. The cause is not known. Round 6's phone leg used the same wrangler without this.

**Found and fixed on the phone:** Settings → Antigravity's "Permission control" value is a sentence, and squeezed into the value
column it wrapped ragged (first line indented, second right-aligned, `p10-agy-settings.png`). It now sits under the title as a
secondary line, as the desktop row has it (`apps/ios/Cypher/Home/AntigravitySettingsView.swift`, `2c60fd71`). Seen after the change
in the rebuilt app: one clean line, "On · Cypher decides every Antigravity tool call" (`p11-agy-settings-fixed.png`).

### Findings, final status (A1–A21, N1–N7, round 7)

"seen" = seen on screen in step 3 at this head; "tested" = only automated tests; "not re-checked" = round 6's status stands.

| id | final status |
|---|---|
| A1 escalated redirect ran outside with no card | **seen on desktop (agy, macOS)**: `date > ~/.cypher-development/agy7-outside-a1.txt` was blocked in the sandbox, then raised "Run `date` outside the sandbox"; after Deny the file does not exist and the header reads "Ran 1 command · 1 blocked · 1 denied" (`r7-24-a1a2-card.png`, `r7-26-a1-denied.png`). Linux: only tested; the new `Runtime sandbox (Linux)` CI job (`6dbbceca`) proves it when the PR runs |
| A2 DNS in the sandbox | **seen on desktop (agy)**: `curl https://example.com` by name in the sandbox → `200` (`r7-26-a1-denied.png`) |
| A3 first compile / home walk | **fixed at the root, seen** under launchd (probe runs + the instance's own index); `97788cb4` |
| A4 two Error cards | not re-checked (round 6: seen) |
| A5 Send with control off | **seen on desktop** (part of N3); iOS: tested only |
| A6 3-minute cap | **seen on desktop** (agy told, splits the work) |
| A7 `code_search` | tested (step 1). Live: **not offered** by agy 1.5.25 to Gemini 4 Hydrogen nor to Gemini 4 Neon ("NO CODE_SEARCH", `r7-25-a7neon.png`), so the gate can't be seen live today |
| A8 iOS agy settings | **seen on iPhone**, and its ragged row fixed and seen again (`2c60fd71`) |
| A9 stopped request answered later | **seen on desktop** |
| A10 steers glued | not re-checked (round 6: partly) |
| A11 reviewing-model error wording | not re-checked |
| A12 display name | **seen**: desktop (agy "Gemini 4 Hydrogen", Claude "Claude Opus 5.5") and iPhone (agy) |
| A13 agy titles | **seen on desktop and in the iPhone list**: generated title via the Claude fallback; the new hint wording tested only (the hint correctly doesn't show here) |
| A14a background "Started" / A14c header | not re-checked |
| A14b "1 subagents" | **seen** (pill) |
| A15 Read chip file name | not re-checked |
| A16a browsing the rail | **seen on desktop**: still Gemini 4 Neon after browsing the Claude rail and closing the picker (`r7-29-a16a-after.png`) |
| A16b default Neon | **seen on desktop and iPhone** (Neon first in the catalogue) |
| A16c tier header | **seen on desktop and iPhone** |
| A17 Settings → Agents | **seen on desktop** (system prompt text, permission-control row) |
| A18 slash menu | **seen on desktop**; iOS tested only |
| A19 image/schedule wording | **seen on desktop**: "…use Cypher's **Routines** feature…" (`r7-30-a19.png`) |
| A20 blank transcript behind a card | **not reproduced** (desktop, the round-6 repro on a freshly focused tab after a UI restart); no fix, as no failing shape exists |
| A21a denied counted as read | **seen on iPhone** ("1 denied") |
| A21b hook plumbing in the model's words | **seen on iPhone** |
| N1 failed subagent call | **seen on desktop** ("Ran 3 subagents · 1 thought · 2 failed") |
| N2 subagent pill | **seen on desktop** ("✕ 2 failed · 1 done"); iOS tested only |
| N3 composer status | **seen on desktop** (off and back on via Settings → Permissions); another device's change: open by design (no push) |
| N4 running driver keeps its start-time setting | docs (step 1) |
| N5 "Stopped" | **seen on desktop**, agy and Claude; iOS tested only |
| N6 wording/colour | **seen on desktop** (system-prompt help); Titles hint wording applied and tested (`e94aead0`) |
| N7 iOS `SessionWindowTests` | tested (step 2 under load; full CypherTests in this step's gates) |
| R7-1 (new) consent folders block a launchd walk | the A3 root cause; fixed, seen |
| R7-2 (new) iOS Settings → Antigravity row wraps ragged | fixed, seen on iPhone (`2c60fd71`) |
| R7-3 (new) local Edge dies during the phone leg | open, cause unknown (rig) |
| R7-4 (new) the `env -i` npm gate can't pass `extensions/cypher-permissions.test.mjs` | test environment: see "Where the briefs were wrong" |

### Gates (step 3)

Run at `c270055c` (code = `e94aead0`; `2c60fd71` after it touches only one iOS view, covered by the iOS rows).

| gate | result |
|---|---|
| `env -i HOME=$HOME PATH=<csa2 node-v24.24.0>/bin:/usr/bin:/bin npm --prefix pi-runtime test` (no install) | **854 tests: 850 pass, 3 fail, 1 skipped** (852 at step 1 + my 2). The 3 are `extensions/cypher-permissions.test.mjs` (risk tiers / `processFacts` / explicit requests). They fail **outside the sandbox too** with that PATH: it has no `/usr/sbin/lsof` and no `gh`. With the normal PATH (`/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin`), outside the sandbox, that file is **116/116** |
| staged suites against `target/agy7/stage` (outside the sandbox) | `agy-driver/driver` 2/2, `agy-driver/bash` 4/4, `extensions/cypher-permissions` 18/18, `policy/ripgrep-fetch` 1/1, `tools/policy-calls` 4/4, `claude-driver/driver` 5/5, `extensions/cypher-permissions-proxy` 1/1 |
| `cargo fmt --all --check` | clean |
| CI headless test stage (`scripts/check.sh` rust-test: 14 crates, `--features cypher-sync/mock-server`, outside the sandbox for openpty): engine lib + `it`, harness, proto, doc, rpc … | **65 binaries, 0 failed** (rc 0, 3.5 min) |
| CI headless clippy (14 crates, `--no-default-features --all-targets -D warnings`) | clean |
| `cargo clippy --workspace --all-targets --locked -D warnings` | clean |
| `cargo clippy -p cypher-ui -p cypher --features cypher/dev-capture -D warnings` | clean |
| `cargo test -p cypher-ui --lib` | **1398 passed, 0 failed, 1 ignored** |
| `xcrun swift-format lint --strict -r apps/ios/Cypher apps/ios/CypherTests` (at `2c60fd71`) | clean |
| iOS CypherTests, full (`-scheme Cypher`, `test-without-building -only-testing:CypherTests`, simulator `agy7s3`, Xcode 27.2) at `2c60fd71` | **949 tests, 6 skipped, 0 failures** (136.5 s) |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |
| not run: `shellcheck.sh` (refused by policy in step 1 too), the Linux CI job (runs on the PR) | — |

### Where the briefs were wrong (all three steps, unsoftened)

- **Step 1's conclusion on A3 ("measured; no code change")** was wrong in substance, though honestly caveated. The complete-walk
  measurement from a shell said nothing about launchd, where every instance and the installed engine's helpers run. Under launchd the
  walk is cut every time, by six folders whose open never returns. The brief's two remedies ("go past the 60 s cap", "prune
  ~/Library") were both wrong, as step 1 said, but so was "add the folder to the protected table only if it can't hold user secrets"
  as the whole answer: three of the six (Desktop, Documents, Downloads) do hold user files, so they needed a probe, not the table.
- **Step 1's gate note "the 3 failures are the sandbox hiding other processes"** is wrong: they fail outside the sandbox too with the
  brief's own `env -i PATH=<node>/bin:/usr/bin:/bin`. The cause is the PATH (no `/usr/sbin/lsof`, no `gh`). Step 1 got 116/116 outside
  only because it ran with a fuller PATH. So the brief's npm gate line, as written, can never be green on this file.
- **This brief: "code_search asked once per chat"** can't be checked live: agy 1.5.25 offers `code_search` neither to Gemini 4 Hydrogen
  (as round 6 found) nor to Gemini 4 Neon (asked in step 3). And per step 1, with the default config it would not ask at all.
- **This brief: "first sandboxed command on a fresh agent dir and a fresh engine dir (time it)"**: the first command is bounded by the
  3 s first-index wait either way (3.1–4.2 s with Pi's ripgrep download); what the fix changes is whether the index behind it is whole.
- **This brief's rig**: the phone-leg doc's `rig.sh` launch path doesn't work on this loaded Mac (XCUITest launch timeout); attach mode
  does. A wrangler started outside the sandbox hangs; one inside works but died twice.
- **Step 2's "A20: step 3 must catch it live"**: it did not reproduce live either, in the exact round-6 shape.

### Decisions for the owner

1. **A3 consent folders.** Under launchd, Desktop/Documents/Downloads are left out of the index while macOS gives the job no
   consent; commands from the same job can't open them either, so nothing is exposed. If you would rather grant the engine access
   (System Settings → Privacy → Files and Folders), the probe will then answer and they are walked. *Recommendation: keep the probe;
   no grant needed.*
2. **Library/Photos, Music/Music, Movies/TV are never walked** (another app's library, like the Photos library already was).
   *Recommendation: accept.*
3. Step 1's and step 2's open decisions stand as they wrote them (A7 default, A13 cost without sign-in, A18 on Claude, A16b tier ids).

### Ship order

After main's pending 0.4.13 / Runtime 1.10.0.1: this branch needs a **Runtime above 1.10.0.1** (bump `pi-runtime/release.json`; the
A3 fix, A7, A12 driver and A13 fallback are Runtime changes), MIN_PLUGIN_VERSION 1.0.2 (unchanged). Then the desktop release with the
engine/UI changes (step 2, Titles wording), then an iOS build (step 2's iOS changes and `2c60fd71`; no min-version gate on iOS).
Old clients are safe: every new doc field is optional (step 2).

### End state

- **Instance `agy-round7` left running** for the owner: engine (pid in `~/.cypher-development/dev-engine-agy-round7/dev.pid`) and UI
  (window on the Mac mini's screen, 1200×800), dev mode, started by launchd job `dev.cypher.agy-round7`. Its chats: the A3, A6, N2,
  Claude footer/stop and title checks above, in space `agy-round7-project`.
  - Status: `CYPHER_DEV_MODE=dev CYPHER_DEV_INSTANCE=agy-round7 target/agy-round7/dev-instance.sh status` (in this worktree).
  - If the window is gone, start it again (engine kept): `launchctl bootout gui/501/dev.cypher.agy-round7` then
    `launchctl bootstrap gui/501 <worktree>/target/agy-round7/dev.cypher.agy-round7.plist`.
  - Stop it all: `CYPHER_DEV_MODE=dev CYPHER_DEV_INSTANCE=agy-round7 target/agy-round7/dev-instance.sh stop all`, then the bootout line.
- **Local Edge left running** (`wrangler dev` on `127.0.0.1:27691`, `target/agy-round7/edge.sh`, log `target/agy-round7/edge4.log`):
  the instance is in dev mode and syncs through it. It is a child of this session's shell, so it may not outlive the session; the
  instance still works locally without it (its engine then logs `registry dial failed` and backs off).
- Rig scripts (all in `target/agy-round7/`): `drive.sh` (desktop clicks/captures), `send.py`/`send-claude.py`, `setup.sh`
  (`perms-on|perms-off|ask|agy|status|get`), `rig.sh` (iPhone, attach mode), `a3/` (the launchd probes and their plists).
- Approvals were left at "Ask me" for every kind on this instance (fresh instances start at "Model first").
- **Simulator `agy7s3` `13606832-0C9E-4A29-A42B-7191E10F6257`: shut down and deleted** (16:28 UTC). No other simulator was created.
- Left on disk: `target/agy-round7/` (rig, logs, captures, launchd probes), `target/agy7/stage` (622 MB Runtime stage the instance
  runs from; keep it while the instance runs), `target/agy7s3/` (iOS derived data, `.xcresult`), `apps/edge/node_modules` (ignored),
  one scratch `.env` with a dummy value under this session's scratchpad (the A20/phone card target). The test file
  `~/.cypher-development/agy7-outside-a1.txt` was never written (A1 denied).
- Not touched: `agy-round4/5/6`, `perm-cards`, the installed app, `~/.cypher` data. The one-shot launchd probe jobs
  (`dev.cypher.agy-round7-a3probe`, `-a3first`, `-a3deep`) were all booted out after use (none is loaded).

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
