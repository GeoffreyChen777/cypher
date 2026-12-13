# agy round 6, step 1: merge of round 5a and main 1.10 into the agy branch

Branch `cypher/agy-round-6`, from `cypher/agy-round-5c` @ `df454fdd`. Commit only (no push, PR, tag or
version bump). Model answering: `PI_MODEL=claude-opus-5-5`. Run 2026-12-13, 10:51–11:18 UTC, on the Mac mini.

Commits, oldest first:

| sha | what |
|---|---|
| `10bc8e53` | merge `cypher/agy-round-5a2` @ `757653d6` (report-only: `docs/development/agy-round-5a.md`), no conflict |
| `dd432489` | merge `origin/main` @ `585199ac` (#111–#114), conflicts resolved below |
| `2e8a86be` | swift-format of my iOS test edits; two broken doc citations from the agy branch fixed |
| `37ed72fb` | todo chip label: main's vector tests vs the agy branch's tool catalogue (below) |
| `23e8bca4` | iOS test literal fix (did not compile) |
| this report | |

## Conflicts and how each was resolved

| file | ours (agy) | main | resolution and why |
|---|---|---|---|
| `pi-runtime/package.json` `test` / `test:staged` | + `extensions/cypher-permissions-access.test.mjs`, the five `agy-driver/*.test.mjs` | + `policy/chat-files`, `protected-home`, `deferred-globs`, `ripgrep-fetch` tests, `claude-driver/artifacts.test.mjs`; staged + `cypher-permissions-proxy`, `ripgrep-fetch`, `claude-driver/artifacts` | **union**, main's order, each of ours inserted after its predecessor in our list. Dependencies: main's (Pi 1.10.0, Landstrip 0.23.1 + landstrip-api, SDK 0.3.346); agy added none. |
| `pi-runtime/release.json` | `1.5.2.8` (round 5's bump) | `1.10.0.1`, node `24.24.0` | **main's**, not bumped (as briefed). |
| `scripts/package-pi-runtime.sh` | agy driver mapper/driver/staged lines after the Claude driver line | Claude line gains `artifacts.test.mjs`; + proxy staged suite; + `artifacts.staged` | **both**: main's Claude line and comment, then the agy lines unchanged. |
| `pi-runtime/policy/discover.ts`, `policy/discover-walk.test.mjs` (add/add) | `ac73f7a9` only (asynchronous, time-bounded walk without ripgrep) | cherry-pick of `ac73f7a9` (`9e94afc2`) plus #113's breadth-first walk, protected-home table, line-buffered ripgrep, rooted globs, ripgrep fetch | **main's** for both. `git log` shows `ac73f7a9` was this branch's only change to either file, and main carries it; as briefed. |
| `pi-runtime/policy/core.ts` `PermissionsInit` | `access?: AccessName` (round 5b's `ACCESS_CAPS`, read-only subagents) | `fetchRipgrep?: RipgrepFetch` (#113) | **both fields**. They are independent. The constructor already merged cleanly with both (`this.access`, `this.fetchRipgrep`). |
| `crates/proto/src/view.rs` | `mod tool_catalogue` / `tool_kept` | `mod todo_chip` | **all three** modules and re-exports. |
| `crates/proto/src/view/tool_chips.rs` `tool_chip_content_raw` | label from the tool catalogue (`tool_display`), detail per kind, Mcp/Unknown via `catalogue_detail`; Todo counted inline | literal labels; Todo through `todo_chip_text` (#113, the only change on main's side) | **ours, with `ToolCall::Todo` → `super::todo_chip_text(items)`**, so the detail comes from main's shared table. |
| `apps/ios/Cypher/Transcript/ToolChipContent.swift` `chipDetail` | catalogue path; todo from `doneCount`/`itemCount` fields that `SessionStore` added | `TodoChip.text(items: fields["items"])`; `SessionStore` now keeps list values (the items themselves) | **ours, with `case "todo": TodoChip.text(items: fields["items"])`**. The parallel `RenderToolCall.todoDoneField`/`todoTotalField` and the block in `SessionStore.swift` that filled them are **removed**. The chip reads the items main now keeps, so desktop and iOS both use `todo-chip-v1.json`. Tests in `ToolCatalogueSnapshots.swift` and `ToolCatalogueTests.swift` now pass real `items`. |

### The todo chip label (`37ed72fb`): a real conflict between the two sides

Main's new vector tests (desktop `transcript::tests::todo_chip_vectors_on_the_desktop_chip`, iOS
`TodoChipTests`) asserted the label `"Todo"`. The agy branch's tool catalogue (`docs/development/tool-catalogue.md`,
decided there: "Tasks · N/M done" on both clients) labels the same chip `"Tasks"`, and its own tests expect that.
The merged code showed "Tasks", so main's desktop test failed (`left: "Tasks" right: "Todo"`).

Resolution: the label belongs to the catalogue and the vector owns only the detail. Both vector tests now assert that the
label equals the catalogue's (`cypher_proto::view::tool_display(..).label` / `tool.toolDisplay.label`) and is
"Tasks". The vector's `about` text said "next to its `Todo` label". It now names the catalogue's label, and so do
the `todo_chip.rs` and `TodoChip.swift` comments. The iOS copy `TodoChip+Data.swift` was regenerated with
`scripts/gen-vector-swift.sh`, and the iOS test checks the copy against the vector. `tool-catalogue.md` no
longer describes the removed `doneCount`/`itemCount`.

### agy's todo / `update_steps` chip

agy has no rendering path of its own. `crates/harness/src/agy/wire.rs` `AGY_PLAN_TOOLS` maps `update_steps` to an
ordinary `ToolCall::Todo`, so with the two changes above, agy's plan chip, Claude's TodoWrite and the mock plan all
take their detail from `protocol/vectors/todo-chip-v1.json` on desktop and iOS. No other inline todo counting is
left: `grep "done).count()"` over `crates/ui` and `crates/proto` finds only `todo_chip.rs`.

## Adaptations for Pi 1.10 / Landstrip 0.23 (#114) and the sensitive-file scan (#113)

I checked every place the agy path touches the sandbox or Landstrip. **No agy-specific code needed changing**,
because agy reaches all of them through shared code that main already adapted:

- **Sandbox self-check (`landstrip doctor`, new Varlink reply format).** The Runtime side is `policy/sandbox.ts`
  `parseDoctorReport`. The agy driver builds its Permissions through `claude-driver/claude-host.ts`
  `chatPermissions` (`agy-driver/runtime.ts:106`), which uses that module. The engine side is
  `crates/engine/src/pi/permissions.rs` `doctor_report`. `crates/engine/src/rpc/antigravity.rs` reads it through
  `pi::permissions::load`, the same as Pi's settings do. No agy file calls `landstrip` or parses doctor output itself.
- **Filter proxy moved to `@landstrip/landstrip-api`.** This is `policy/sandbox.ts` `startFilterProxy`, which is
  shared. Cypher's bash over MCP (`agy-driver/mcp-bridge.mjs` → `tools/checked-tools.ts`) runs through it.
  `agy-driver/bash.staged.test.mjs` passed against the 0.23.1 stage.
- **Ripgrep fetch before the first sensitive-file index (#113).** Main added `fetchRipgrep: piRipgrepFetch()` to
  `chatPermissions` in `claude-host.ts`. agy uses that same function, so agy chats get it too.
- **Permission card 3 (#112).** agy's cards come from `ClaudePolicy` (`AgyPolicy extends ClaudePolicy`), and
  through it from main's `policy/card.ts`: header option A, with "Requested by" from `facts.requester`
  (`runtime: "Antigravity"`). A subagent's name is added in the root mirror by `PermissionCard::name_requester`
  (`crates/engine/src/session/engine.rs`), whatever the runtime. Nothing in the agy path builds its own card.

## Two doc citations fixed (`2e8a86be`)

`scripts/tests/check-doc-links.py` failed on two citations that came from the agy branch, not from this merge:

- `docs/development/antigravity-fixes-step3.md` cited the flaky-test census (flaky-tests.md under docs/development), which exists only on
  `cypher/no-flakes`. It now names the census by branch instead.
- `scripts/agy-probe/tool-split/README.md` names a notes file (notes.md under docs) inside the probe's template repo. It was added
  to the checker's `FOREIGN_CITATIONS` table.

## Gates (all on HEAD `23e8bca4` or its code-identical parent; this report changes only docs)

| gate | result | where |
|---|---|---|
| `cargo fmt --all --check` | clean | sandbox |
| `cd pi-runtime && npm test` list (node --test, `--test-timeout=120000`, `env -i`, no CYPHER_/PI_ vars), Node 24.19.0 | 839 tests: 838 pass, 0 fail, 1 skipped | sandbox |
| same list on the stage's Node **24.24.0** (main's `nodeVersion`) | 839: 838 pass, 0 fail, 1 skipped | sandbox |
| `crates/harness/src/pi/bot-tools.test.mjs` (CI runtime stage) | 8/8 | sandbox |
| staged suites against a stage of this HEAD: all 17 in `test:staged` (incl. main's `claude-driver/artifacts.staged`, `cypher-permissions-proxy.staged`, `policy/ripgrep-fetch.staged`) + `agy-driver/driver.staged` + `agy-driver/bash.staged` | 69 tests, 69 pass, 0 fail | **outside** (real Seatbelt can't nest) |
| headless crates `cargo test --no-default-features` (CI's 14 packages, minus cypher-engine), `--features cypher-sync/mock-server` | 947 passed, 0 failed (60 test binaries) | sandbox |
| cypher-engine `--lib` | 566 passed, 0 failed, 2 ignored | sandbox |
| cypher-engine `it` (binary `target/debug/deps/it-bc910f54f9e9cca6`, run directly from `crates/engine`) | 453 passed, 0 failed, 5 ignored, 73 s | **outside** (openpty) |
| `cargo test -p cypher-ui -p cypher-sync --lib` (CI macos-test) | 1383 + 89 passed, 0 failed, 1 ignored (after `37ed72fb`; before it, 1 failure: the todo label above) | sandbox |
| `cargo test --no-default-features -p cypher-proto` (re-run after the todo comment edits) | 217 passed, 0 failed | sandbox |
| `cargo clippy --workspace --all-targets --locked -D warnings` (CI macos-lint) | clean, at `2e8a86be` and again at HEAD | sandbox |
| `cargo clippy -p cypher-ui -p cypher --features cypher/dev-capture -D warnings` | clean | sandbox |
| CI headless clippy (`--no-default-features`, the 14 packages incl. cypher-doc and cypher-rpc, `--all-targets`) | clean | sandbox |
| iOS `CypherTests`, own simulator `agy-round6-step1` (`74C296D7-…`, iPhone 17, iOS 27.2, Xcode 27.2), one full run | 934 tests, 6 skipped, 0 failures | **outside** (CoreSimulator). The first run failed to compile one of my test literals, fixed in `23e8bca4`. The simulator was deleted afterwards. |
| `swift-format lint --strict` over Cypher, CypherTests, CypherUITests (Xcode 27.2) | clean | sandbox |
| `python3 scripts/tests/check-doc-links.py` | verified (after `2e8a86be`) | sandbox |
| CI lint stage: `check-crate-layers.py`, `compileall scripts`, `bash -n scripts/*.sh`, `node --check` on every `*.mjs` | all clean | sandbox |

### How the stage was built

`scripts/package-pi-runtime.sh` needs Node 24.24.0 exactly, which isn't installed under `~/.local` (only 24.19.0),
and its `rm -rf` lines may trigger an approval. So `target/agy6/overlay-stage.sh` (kept in the worktree, untracked)
APFS-clones the stage that `cypher-claude-sdk-artifacts-2` built from main. That stage has the same
`package-lock.json` (checked with `cmp`), the patched `node_modules` and Node 24.24.0, with Landstrip 0.23.1. The
script then copies every source file the packaging script stages from this checkout, including the agy-driver
and agy-plugin files. A `cmp` of all 101 staged source files against `pi-runtime/` found 0 differences. Pruning and
the archive step were not done; neither affects the tests.

`pi-runtime/node_modules` came from `cypher-claude-sdk-artifacts-2` too (`cp -c -R`; same lock as main and HEAD),
not from round 5c, whose node_modules are Pi 1.5.2's. Every non-optional package in the lock matches. The only
entries missing are 85 optional peers that the source install doesn't have either.

## Not run

- `scripts/ci/shellcheck.sh`: the permission policy refused it in this unattended run (its `rm -f` could touch
  another chat's worktree), and `shellcheck` isn't installed on this machine anyway. Untouched by the merge, apart
  from the packaging script's conflict lines, which pass `bash -n`.
- CI `rust-build` stage (`development_profile`, `development_auth_tests`, production-profile and Linux CLI checks).
- CI `macos-test`'s swiftc vector programs (stream-preview, device-trust, command-signing, e2e). None of their
  inputs changed here.
- `edge`, `workflows` (actionlint) and the `scripts` unittest stage.
- No live check. That is step 2's job.

## For the next step (live agy audit on a fresh dev app from this head)

- The Runtime is now **1.10.0.1 on Node 24.24.0** (Pi 1.10.0, Landstrip 0.23.1, SDK 0.3.346). A dev app needs a
  stage built for that version, and the packaging script needs `node` 24.24.0 first on PATH. One exists at
  `/Users/administrator/.cypher/worktrees/cypher/cypher-claude-sdk-artifacts-2/target/csa2/node-v24.24.0`. A stage
  of exactly this HEAD's Runtime files is at `target/agy6/stage` in this worktree (not pruned).
- Worth seeing live on agy: the todo chip now reads **"Tasks · 1/2 done"** on desktop and iOS from the shared table
  (iOS's former `doneCount`/`itemCount` path is gone, so an iOS chip of an older doc is computed from its `items`).
  Also: the sandbox self-check reports agy "on" with Landstrip 0.23's Varlink doctor output; Cypher bash over MCP
  in the 0.23 sandbox, including a filtered-network command (proxy now in landstrip-api); a fresh agent dir's
  first sensitive-file index with Pi's fetched ripgrep; and a card from a background agy subagent showing the
  subagent name only in "Requested by" (#112).
- Known from round 5: agy cuts every MCP call at 180 s, and the instance `agy-round5` is the owner's. Don't touch it.

## Briefing check

- "If node_modules is missing, copy from round-5c only if package-lock.json is unchanged vs main": HEAD's lock
  equals main's, but round 5c's node_modules were installed for the **old** lock (Pi 1.5.2), so copying them would
  have been wrong. I copied a main-lock install from another worktree instead.
- "PATH must have `~/.local/node-v24.19.0/bin` first for packaging": main's `release.json` now pins Node
  **24.24.0**, so the packaging script refuses 24.19.0.
- The expected conflicts in "permission card code, tool catalogue / tool-display vectors, agy driver policy" did
  not happen as such. The card code and the vectors merged cleanly. The real catalogue clash was the todo chip
  **label** asserted by main's new tests, which git did not flag, and the only policy conflict was the
  `PermissionsInit` field in `core.ts`.
