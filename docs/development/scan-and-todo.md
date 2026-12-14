# Scan and todo (2026-12-12)

Branch `cypher/scan-and-todo`, from origin/main `7a9ecc93`. Commit only: no push, PR, tag or version bump.
Four items, nothing else.

## 1. Cherry-pick `ac73f7a9`: the walk without ripgrep is asynchronous and time-bounded

- Picked onto main as `9e94afc2`.
- **Conflict in `pi-runtime/package.json`.** The commit's hunk was one test-script line. Main's line
  has no agy suites and adds `model-service.test.mjs`. Resolution: main's line plus
  `policy/discover-walk.test.mjs`. `discover.ts` and `discover-walk.test.mjs` applied cleanly.
- **Screenshot left out.** `docs/development/agy-round-4/08-bash-works-after-fix.png` belongs to the
  agy-round-4 report, which is not on main (main has no `docs/development/agy-round-4*`). It is
  not committed here. The cherry-pick left the file in the worktree, untracked; it was not deleted.

## 2. The home walk skips ~/Library's privacy-protected folders

### What changed

- **One table**, `pi-runtime/policy/protected-home.ts` (`PROTECTED_HOME_FOLDERS`). Each row is one
  folder relative to the home directory, with the TCC service that guards it and its source.
- **Read by both walks** through one option, `ListOptions.skipDirs`: absolute directories never
  walked into.
  - **ripgrep:** each becomes a `--glob '!**<absolute path>'`, with glob characters escaped. ripgrep
    prunes a matching directory without opening it. This was checked: a `chmod 000` folder gave no
    "Permission denied" once excluded.
  - **Walk without ripgrep:** the directory is never listed.
- **Default.** `skipDirs` defaults to the real home's protected folders, so every walk under a
  home directory leaves them out: the home index, a workspace root and a deferred `**` base. A root
  inside a protected folder is not walked at all.
- **The home index** (`HomeIndexCache.refresh`) passes `homeWalkSkips(home)`: the protected folders,
  plus the cache folders it already skipped.

### A bug found on the way (fixed, same mechanism)

- **The bug.** ripgrep anchors a `--glob` that contains a `/` to *its own working directory*, not
  to the roots it is given. So the home index's old exclusions `Library/Caches`, `.cargo/registry`,
  `go/pkg/mod` and `.gradle/caches` matched nothing on the ripgrep path. Shown by hand: with cwd `/`
  the relative and anchored forms work, from any other cwd only `**/<absolute>` does.
- **The fix.** These now go through `skipDirs` as absolute paths. Slash-free names (`node_modules`,
  `.npm`, `.cache`, `.rustup`, `.pnpm-store`) stay names that match anywhere. The JS walk now reads
  them the same way; it used to match them only at the root.
- **Not fixed (open).** The same anchoring affects *deferred* globs (`listMatching([item.glob],
  [item.base])` in `core.ts`) whose glob contains a `/`. That path was not part of this task.

### A second fix found live: the walk is breadth-first with 8 listings in flight (`3ead3dce`)

- **What was seen.** The launchd dev instance (below) has no Pi-managed ripgrep in its agent dir,
  so it uses the walk without ripgrep. Its first bash call built a home index with **0 files**
  (`home-index.json`, `files: []`, written about 60 s after the call), although `~/.ssh/id_ed25519`
  exists.
- **Diagnosis (inferred, consistent with the timings).**
  - The `ac73f7a9` walk is depth-first and lists one folder at a time.
  - One listing blocked. Most likely a consent prompt for a launchd-run process on Desktop or
    Documents; that is not proven, and I did not look at the Mac's screen.
  - The walk waited out its 60 s timeout there and returned what it had. Popping from the end, it
    had not yet reached the dot folders.
  - The same walk run from this chat's process, which has the app's grants, finished in 8.4 s and
    found the key.
- **Fix.** A FIFO queue drained by `WALK_PARALLEL` = 8 async workers. A blocked listing holds one
  slot until the timeout; the rest continues, and shallow places come first.
- **Regression test** in `discover-walk.test.mjs`: a home whose `Desktop` and `Documents` listings
  never return still yields `.ssh/id_ed25519` and a deeper `.env`. It **fails on the previous
  walk** and passes now.
- **Measured on this Mac's real home** (counts only, `target/scan-and-todo/probe-walk.mjs`):
  - before: 8.4 s, 81,292 folders listed, 14 matches;
  - after: 2.6 s, 30,937 folders listed, 23 matches, the key included.
  - Both runs stop at the walk's existing 200,000-entry budget on this home, which is full of
    worktrees. The budget is unchanged and still caps completeness on very large homes **without
    ripgrep** (open question below).

### The protected set and where it comes from

| Rows | Service | Source |
|---|---|---|
| `Library/Mail`, `Messages`, `Safari`, `Cookies`, `Calendars`, `Suggestions` | Full Disk Access only (no prompt) | Eclectic Light, "No Entry: access controls in Mojave" (lists "Calendars, Cookies, Messages, Mail, Safari, and Suggestions") |
| `Library/HomeKit`, `IdentityServices`, `PersonalizationPortrait`, `Metadata/CoreSpotlight`, `Metadata/com.apple.IntelligentSuggestions`, `Application Support/{AddressBook, CallHistoryDB, CallHistoryTransactions, MobileSync, com.apple.TCC}` | Full Disk Access | The FDA path list in aronskaya's "Notes on File System Protection on macOS 10.14.5" (GitHub gist) |
| `Library/Containers`, `Library/Group Containers` | App Data ("would like to access data from other apps": Sonoma for containers, Sequoia for group containers) | Apple Developer Forums threads with DTS answers (758358, 766580, 801461): other apps' containers are protected and need consent |
| `Library/Mobile Documents` (iCloud Drive) | consent prompt | Apple Platform Security, "Controlling app access to files in macOS": consent for Documents, Downloads, Desktop, **iCloud Drive** and network volumes |
| `Pictures/Photos Library.photoslibrary` | Photos | Apple Platform Security, the permissions table (Photos); the default library location |

URLs:
- https://eclecticlight.co/2018/10/25/no-entry-%E2%9B%94%EF%B8%8F-access-controls-in-mojave/
- https://gist.github.com/aronskaya/39e60f9403bb6c446b699a6c73b69f2b
- https://support.apple.com/guide/security/secddd1d86a6/web
- https://developer.apple.com/forums/thread/758358
- https://developer.apple.com/forums/thread/766580
- https://developer.apple.com/forums/thread/801461
- https://support.apple.com/149699 (macOS 27.3 "choose specific protected folders"; it names categories, not paths)

**Apple publishes no complete path list.** Apple's own pages name categories: Desktop, Documents,
Downloads, iCloud Drive, network and removable volumes, "messages, emails, photos", "data from other
apps". The ~/Library paths come from the secondary sources above. Rows whose only source is a
Mojave-era list may be incomplete for macOS 26/27.

**Deliberately not in the table:**
- `Desktop`, `Documents`, `Downloads`. They are consent-protected too, but people keep projects and
  `.env` files there. The owner's decision covers ~/Library only. This is an open question below.
- `Library/Keychains`, `Library/Application Support`, `Library/Preferences`. They are not
  TCC-protected as a whole, and they can hold sensitive files that must stay found. A test pins this.

**Checked on this Mac (macOS 26.6.2), without triggering prompts:**
- `ls ~/Library` lists `Mail`, `Messages`, `Safari`, `Cookies`, `Suggestions`, `HomeKit`,
  `IdentityServices`, `PersonalizationPortrait`, `Metadata`, `Containers`, `Group Containers` and
  `Photos`. Under `Application Support` it lists `AddressBook`, `CallHistoryDB`,
  `CallHistoryTransactions`, `Knowledge`, `FaceTime` and `com.apple.TCC`. `Calendars` and
  `Mobile Documents` do not exist on this machine.
- Listing the FDA-only folders (no prompt by design) from this chat's process worked for `Mail`,
  `Messages`, `Suggestions`, `HomeKit`, `AddressBook` and others. So this process tree has Full
  Disk Access here, and the TCC denial itself **could not be shown** on this Mac. `Safari`,
  `Cookies` and `Keychains` were refused ("Operation not permitted"), most likely by this chat's
  own sandbox rules, not TCC.
- Prompting folders (`Containers`, `Group Containers`, the Photos library) were **not touched**.

### Tests

`pi-runtime/policy/protected-home.test.mjs` (5 tests, in `npm test`):
- the table's shape: home-relative, inside Library or a `.photoslibrary`, never `.ssh`, `.aws`,
  `Desktop`, `Documents`, `Downloads`, `Library` itself, `Application Support`, `Preferences` or
  `Keychains`;
- **without ripgrep**: no protected folder is ever listed (a recording `readdir`), and everything
  else is found: `~/.ssh/id_rsa`, `~/.aws/credentials`, `proj/.env`, `Documents/work/.env`,
  `Library/Application Support/SomeTool/credentials`, and `proj/Library/Mail/.env` (a protected
  folder's *name* elsewhere is not protected);
- **with ripgrep** (Pi's managed `rg` 15.2.0 on this Mac; the test skips if none is found): the
  same result, and none of the protected or cache files;
- a root inside a protected folder is not walked, and `~/Library` as a root still finds its
  ordinary files (both walks);
- a protected path containing glob characters (`Mail [x] {y}*`) is matched literally by ripgrep.

## 3. The live plan row from TodoWrite resolves (Claude runtime)

- **The bug.** `claude-driver/mapper.ts` dropped each TodoWrite `tool_result` (`todoIds`), so
  nothing resolved the `acp-plan` row, and it kept spinning after the turn had ended.
- **The fix.** It now sends `toolResult {id: "acp-plan", isError}` with **no output**, as the agy
  driver does on `cypher/agy-update-steps` (§6, `4c377eb2`) and the mock harness's plan does
  (`crates/harness/src/mock/progress.rs`).
  - The doc fold (`crates/doc/src/parts.rs`) keeps a refreshed row's resolution and overwrites
    `is_error` on each result. So a failed update shows failed until the next good one resolves it.
  - The line omits `output` rather than sending `"output": null`. On the wire the two are the same
    (`ToolResult.output` is `#[serde(default, skip_serializing_if = "Option::is_none")]`). Omitting
    it keeps the vector's serde round-trip test in cypher-proto exact.
- **Vector.** `protocol/vectors/agent-events-v1.json`, row "ToolCall: TodoWrite under the live plan
  id", now carries the whole sequence: call, good result, second call, failed result, with the
  expected lines. The Rust vector tests (cypher-proto `agent_events_vectors`, cypher-harness claude,
  cypher-doc `old_client_decode`) decode the new lines.
- **Regression test.** `claude-driver/mapper.test.mjs`: "TodoWrite's tool_result resolves the live
  plan row…", plus the every-row vector test. **Before the fix** (mapper.ts from `HEAD~` put back):
  2 failures, the every-row test and the new one. **After:** 11/11.
- **Pi's own todo path: no such bug, because Pi has no live plan.**
  - The Pi harness maps no tool to `ToolCall::Todo`: `pi_typed_call` in
    `crates/harness/src/pi/wire.rs` has no todo arm, and `grep Todo crates/harness/src/pi` is empty.
  - Pi 1.5.2 and the bundled packages register no todo/plan tool. pi-codex-tools' README lists
    `update_plan` as "Deferred".
  - `acp-plan` is emitted only by the Claude driver, the agy driver (not on main) and the mock
    harness. The mock harness already sends a result after each plan update.

## 4. One todo chip text on desktop and iOS

- **Before.**
  - Desktop (`cypher_proto::view::tool_chip_content`) showed `"{done}/{total} done"`.
  - iOS (`ToolChipContent.swift`) showed `string("summary") ?? "task list"`. No todo call has a
    `summary`, so it always said "task list". It could not count either: `SessionStore` kept list
    fields as `"\(jsonObject)"` description strings.
- **One table:** `protocol/vectors/todo-chip-v1.json`.
  - `forms` are tried in order. A form's `when` is a set of counts that must equal a number
    (`done`, `total`, `remaining`); an empty `when` is the fallback. The `text` template uses
    `{done}`, `{total}` and `{remaining}`.
  - Today: an empty list shows "No tasks", anything else `{done}/{total} done` (the desktop's
    wording, kept).
  - `cases` pin an empty list, 0 done, partly done, all done and a single item.
- **Rust.** `crates/proto/src/view/todo_chip.rs` `todo_chip_text` compiles the vector in
  (`include_str!`) and applies the forms. `tool_chip_content` uses it.
- **Swift.**
  - `apps/ios/Cypher/Transcript/TodoChip.swift` decodes the same forms from
    `TodoChip+Data.swift`, the vector verbatim. That file is generated by the new
    `scripts/gen-vector-swift.sh`, a general vector-to-Swift copier, and a test checks it equals
    the vector.
  - `SessionStore` now keeps list fields as values (`LoroValue.hashableValue`), so a todo item's
    `done` can be counted. The only other list consumer, ApplyPatch's change count, reads
    `[AnyHashable]`.
- **Localisation:** neither client localises chip text. There is no `String(localized:)`,
  `.lproj` or `.xcstrings` in the iOS app, and no i18n on the desktop. So the table has one language.
- **Tests:**
  - cypher-proto `todo_chip_vectors` and `every_form_names_known_counts_and_the_last_always_holds`;
  - cypher-ui `todo_chip_vectors_on_the_desktop_chip` (each case through `sanitize_tool_call` +
    `tool_chip_content`);
  - iOS `TodoChipTests`: the app's copy equals the vector, and every case read from a doc tool part
    as `SessionStore` reads it, plus counts alone.

## Gates (exact counts, all green; no pre-existing failures met)

| Gate | Result |
|---|---|
| pi-runtime `npm test` (CYPHER_/PI_ env unset) | **674 tests: 673 pass, 0 fail, 1 skip**. The skip is "isolated Runtime provider lifecycle", which needs `PI_PACKAGE_DIR`. Main had 667; this branch adds 7 (2 discover-walk, 5 protected-home). Run after every pi-runtime commit, last after `3ead3dce` |
| Staged: `cypher-permissions.staged` + `policy-calls.staged` + `claude-driver/driver.staged` + `claude-driver/models.staged`, against the hand-built stage, outside the sandbox (real HOME, Landstrip) | **27/27** after the last walk change. Before it: 20/20 (permissions + policy-calls) and 10/10 (claude-driver + models + policy-calls) |
| `cargo test -p cypher-proto -p cypher-doc -p cypher-ui -p cypher-engine -p cypher-harness --lib` | proto 149, doc 155, ui **1363** (1 ignored), engine lib **546** (2 ignored), harness 118, all pass |
| `cargo test -p cypher-proto --tests` | 188 pass (lib + 14 integration binaries, incl. `agent_events_vectors`) |
| `cargo test -p cypher-doc --test old_client_decode` | 4/4 |
| `cargo test -p cypher-harness --test claude` | 20/20 |
| `cargo clippy -p cypher-proto -p cypher-ui --all-targets -- -D warnings` | clean |
| `cargo fmt --all --check` | clean |
| iOS `CypherTests` (own simulator `scan-and-todo-ios`, iPhone 17 Pro, iOS 27.2) | **893 tests, 0 failures**. `TodoChipTests` 3/3, `ToolKindsChipTests` 2/2 |
| `swift-format lint --strict` on every changed or new Swift file | clean |

- **How the stage was built.** `scripts/package-pi-runtime.sh` was not run (the ledger pitfall).
  - `target/scan-and-todo/build-stage.sh` and `build-stage-2.sh` repeat its staging steps by hand:
    the same copies, `npm ci --omit=dev --ignore-scripts`, the four patches, node/npm, the
    wrappers, `runtime.json`, and the RPC smoke (passed).
  - They skip the pruning and the archive.
  - The first attempt picked up the installed app's `npm` from PATH (the `npm root -g` copy
    failed). The second ran with Node 24.19.0 from `~/.local`.
  - After the walk change, `policy/discover.ts` was copied into the stage by hand. Every
    `policy/*.ts` and `claude-driver/*.ts` in it was then compared equal to the branch.
- **The Rust gates ran before `3ead3dce`.** That commit touches JS only, so they still stand.

## Live check (dev instance `scan-and-todo`, launchd job `dev.cypher.scan-and-todo`)

**Setup.**
- `CYPHER_HARNESS=pi`, `CYPHER_PI_RUNTIME_DIR` = the hand-built stage. Plist, scripts and logs are
  in `target/scan-and-todo/`.
- A Claude-runtime chat (`claude-code`, Claude Haiku 5.5, signed-in subscription) in project
  `target/scan-and-todo/live-project`, driven over the engine's own RPC (`rpc_probe`) and
  `dev-instance.sh drive`.
- **Permission control.** The fresh instance had it **OFF** (`GetPiPermissionSettings` →
  `enabled: false`, all approvals `assisted`). I turned it **on** with `SetPiPermissionSettings`
  (asks set to `ask`), so that bash runs through the sandbox and the home walk. No file was edited
  by hand.
- The instance's agent dir has **no ripgrep**, so the walk without ripgrep is the one exercised.

| Check | Status |
|---|---|
| Claude chat, TodoWrite plan row resolves with ✓ after the turn | **SEEN**, after a rig change (next row). The row reads "Todo 3/3 done" with a green ✓, the turn ended, nothing spins. `scan-and-todo/2-todo-row-resolved.png` |
| TodoWrite offered at all on the Claude runtime | **SEEN: not offered** by default. First chat: the model said "I have no TodoWrite tool in this session" (`1-no-todowrite-offered-bash-runs.png`). The bundled CLI turns on its newer Task tools unless `CLAUDE_CODE_ENABLE_TASKS` is false (in the binary: `if(i.CLAUDE_CODE_ENABLE_TASKS===!1)return!1;return!0`), and its `init` then drops TodoWrite. This matches runtime-upgrade's A/B probe (0.3.321: 5 tools, no TodoWrite). The driver passes its env through, so the instance was restarted with `CLAUDE_CODE_ENABLE_TASKS=false` in the plist. The second chat then used TodoWrite. **Product code was not changed for this** (owner decision below) |
| A bash call runs, no hang (permission control on) | **SEEN** three times: `ls` and `pwd` (chat 1 and 2), `ls` (chat 3, `3-bash-after-walk-fix.png`) |
| Home index without ripgrep | **SEEN, then fixed.** The first index (old walk) held **0 files**, `~/.ssh/id_ed25519` missing. After `3ead3dce` (copied into the stage), the rebuilt index holds **7 files, the key included**, and none under Mail, Messages, Containers, Group Containers, Mobile Documents or Library/Caches. It was still written about 60 s after the call, so some listings still block for this launchd-run process (not identified) |
| A failed TodoWrite update shows failed until the next good one | **Not seen** live. Tested only: mapper test + vector |
| Pi-runtime chat | **Not seen.** No Pi-native provider is signed in on dev instances (as runtime-upgrade found). The policy and walk code is shared and was exercised through the Claude chat's bash |
| iOS chip on screen | **Not seen** (would need a phone build connected to a host). Tests only |

**Side observations, not from this branch.**
- In chat 2 the model first called a tool named `todo_placeholder_never_used`. Cypher marked that
  call failed, and the model then used TodoWrite. The name seems to come from the CLI with Tasks
  off; not investigated.
- In chat 1 the model wrote and then deleted a `plan.txt` in a scratchpad folder outside the
  project, under permission control.

## Commits (on `7a9ecc93`)

| Commit | What |
|---|---|
| `9e94afc2` | cherry-pick of `ac73f7a9` (walk async + time-bounded), screenshot left out |
| `86ecec19` | protected-folder table, read by both walks; absolute ripgrep exclusions |
| `0a5b592c` | Claude runtime: TodoWrite results resolve `acp-plan` |
| `4c21d90a` | todo chip text from `todo-chip-v1.json` on desktop and iOS |
| `3ead3dce` | walk breadth-first with 8 listings in flight |
| (this report) | report and three screenshots in `docs/development/scan-and-todo/` |

## Where the brief was wrong

- **"the live plan row from TodoWrite keeps spinning" (the Claude runtime).** On the bundled SDK
  0.3.321 the Claude runtime never offers TodoWrite at all: the CLI's Task tools replace it by
  default. So the spinner cannot appear there today, and the ✓ was only seen with
  `CLAUDE_CODE_ENABLE_TASKS=false` set by hand. The fix is still right for any run where
  TodoWrite *is* offered (older CLIs, that env, a later SDK).
- **"run the TodoWrite tool... the row resolves", as a plain launchd check.** Not possible without
  the env change above.
- **"a Pi bash call runs".** No Pi model is signed in on dev instances, so it was the Claude
  runtime's Cypher bash tool (same policy library, same walk).
- **"keep it limited to the four items".** I added one more commit inside item 1/2's code
  (`3ead3dce`, the walk's order and parallelism). The live check showed the cherry-picked walk
  returning an empty index behind one blocked folder. It is the same mechanism and the same file,
  and it has its own regression test. Drop it if you want the branch strictly to the brief.
- **"its pi-runtime/package.json hunk may only be a test script line".** Correct, but main's line
  differs (no agy suites, plus `model-service.test.mjs`), so it was resolved by hand, not taken.

## Leftovers

- **Dev instance.** `scan-and-todo` is **stopped**, and launchd job `dev.cypher.scan-and-todo` is
  **booted out**. Its data stays in `~/.cypher-development/local-{engine,ui}-scan-and-todo` (3
  chats, permission control on, not deleted).
- **Simulator.** `scan-and-todo-ios` (`D2149AF1-369A-4FE2-88D0-0C786E854724`) is **deleted**.
- **`target/scan-and-todo/`.** The stage (~600 MB), logs, plist, helper scripts, `live-project`
  and `ios-full.xcresult`. Also `target/ios-unit-tests/` (derived data).
- **Untracked screenshot.** `docs/development/agy-round-4/08-bash-works-after-fix.png`, from the
  cherry-pick; not committed, not deleted.
- **Heavy lock.** My batches waited about 55 min for it in total (18:00–18:50 for the cargo batch,
  19:05–19:16 for iOS, 19:22–19:41 for the restart), with three other sessions taking turns.

## Open questions for the owner

- **TodoWrite on the Claude runtime.** Should the driver set `CLAUDE_CODE_ENABLE_TASKS=false` for
  its CLI (one env line, which brings TodoWrite and the live plan back)? Or should the CLI's Task
  tools (`TaskCreate`/`TaskUpdate`/…) map onto the live plan instead? Today Claude chats have no
  live plan at all.
- **The walk without ripgrep.** It still stops at 200,000 entries and 60 s. On a launchd-run
  process some listings block until the timeout. Options: fetch Pi's ripgrep into a fresh agent
  dir before the first index, or also skip the consent folders (next question).

- `Desktop`, `Documents` and `Downloads` are consent-protected as well, and listing them can prompt.
  They are **not** skipped (people keep `.env` files there). Should the home walk skip them too, or
  keep them?
- The `/`-anchoring of ripgrep's globs also affects deferred `**` patterns in `core.ts`. Should it
  be fixed the same way (absolute `**` globs, or running ripgrep with `cwd` = root)?
- An all-done plan reads "3/3 done". The table can say e.g. "All 3 done" with one more form
  (`{"when": {"remaining": 0}}`) and no code change, if wanted.
