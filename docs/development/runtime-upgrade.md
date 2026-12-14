# Runtime upgrade

The owner asked: "升级一下 pi runtime，还有所需要的所有插件版本". The work comes in steps on
branch `cypher/runtime-upgrade` (from `origin/main` @ `7a9ecc93`). Every step is commit only.

## Step 1 — small pins (2026-12-11/12)

### Result in one paragraph

pi-devin, pi-codex-tools, zod and the bundled Node are upgraded and tested. **The Claude Agent SDK
was upgraded and then reverted to 0.3.321.** With 0.3.341, every Claude-runtime chat of a
signed-in user refuses to start (seen live, and confirmed by an A/B probe; see "The Agent SDK
0.3.341 blocker" below). Moving it needs driver and permission-policy work, which does not belong
in a pins-only step.

### Versions as pinned

Every version was re-checked with `npm view <pkg> version` on 2026-12-11 at 23:44 UTC. Node was
re-checked in `https://nodejs.org/dist/index.json`. No newer patch had landed than the brief named.

| Package | Old | New | Note |
|---|---|---|---|
| `@anthropic-ai/claude-agent-sdk` | 0.3.321 | **0.3.321 (kept)** | 0.3.341 tried in `a7ab3667`, reverted in `73857c49`; see below |
| `@buyong/pi-devin` | 0.1.16 | 0.1.19 | now one bundled `dist/` with no npm dependencies |
| `pi-codex-tools` | 0.4.1 | 0.4.2 | patch anchors unchanged (see below) |
| `zod` | 4.5.4 | 4.6.7 | |
| Node (bundle + CI) | 24.19.0 | 24.24.0 | released 2026-12-07; LTS "Krypton"; flagged a security release in `index.json` |
| `@earendil-works/*` (Pi) | 1.5.2 | untouched | the newest is 1.10.0, left for a later step |
| `@landstrip/landstrip` | 0.18.38 | untouched | the newest is 0.23.1, left for a later step |
| `@lll9p/pi-better-compaction`, `pi-provider-newapi`, `pi-web-search` | 0.7.4 / 0.5.1 / 1.7.0 | unchanged | already the newest |

**Lockfile.** `pi-runtime/.npmrc` sets `legacy-peer-deps=true`. A plain
`npm install --package-lock-only` therefore *drops* `@modelcontextprotocol/sdk` and its tree, 91
packages in all. That package is only a peer of the Agent SDK, but `core.mjs` of the Agent SDK
imports it statically, so `import { query }` would fail in the bundle. The previous lock had peers
resolved, so the lock was regenerated with
`npm install --package-lock-only --ignore-scripts --legacy-peer-deps=false` (npm 11.21.3,
Node 24.24.0). The final lock diff against `7a9ecc93` changes only:
- the versions of pi-devin, pi-codex-tools and zod;
- the removal of pi-devin's former dependencies (`effect`, `@effect/platform-node*`, `protobufjs`,
  `@types/ws`, a nested `ws`).

Anyone touching this lock later must use the same flag.

**pi-devin 0.1.19, worth knowing**
- Its `devDependencies` are built against Pi **1.9.0**, while we bundle Pi 1.5.2. Its peer range is
  `*`, it loads in the staged Pi (RPC smoke, unit test "Devin is a subscription provider loaded
  from its bundled extension"), and the Pi step will move Pi anyway.
- Devin itself was not exercised live: the dev instance is signed out of Devin.
- User-visible (its CHANGELOG): SWE-2.1 is now two models, `swe-2-1` and
  `swe-2-1-fast-mode-ultrafast`. Anyone who had selected `devin/swe-2-1` or a SWE-2.1 UID with a
  level must select the model again. This belongs in the release notes.

### Build-time patches re-checked

| Patch | Package | Moved? | Result |
|---|---|---|---|
| `pi-runtime/patches/pi-ai-response-model.mjs` | `@earendil-works/pi-ai` | no | applied unchanged |
| `pi-runtime/patches/pi-coding-agent-cwd-context-files.mjs` | `@earendil-works/pi-coding-agent` | no | applied unchanged |
| `pi-runtime/patches/pi-coding-agent-grep-spawn-hook.mjs` | `@earendil-works/pi-coding-agent` | no | applied unchanged |
| `pi-runtime/patches/pi-codex-tools-permissions.mjs` | `pi-codex-tools` | 0.4.1 → 0.4.2 | pin moved to 0.4.2; anchors unchanged |

The 0.4.1 and 0.4.2 tarballs (`npm pack`) were diffed, and each anchor was looked up literally in
0.4.2:
- **"fs imports"** (`import { lstat, readlink, realpath, open, mkdir, unlink, writeFile } from "node:fs/promises";`
  in `src/apply-patch.ts`): present once.
- **"native file tools"** (the `builtin:${name}` test in `extensions/index.ts`): present once.
- The set of `fs` call sites in `apply-patch.ts` is identical in both versions: lstat 1,
  readlink 1, realpath 1, open 1, mkdir 1, unlink 2, writeFile 1. So no new unhooked write path
  appeared.
- What 0.4.2 changed: `UpdateChunk.lineKinds` plus line-ending preservation for mixed LF/CRLF
  files, and the `keyHint` pass-through in the preview. Neither touches the hooked operations.
- All four patches printed their "patched" line when the stage was built. The staged permission
  suite applies a patch through the hook and passed.

No other patch targets a package that moved. None targets the Agent SDK.

### The Agent SDK 0.3.341 blocker

**Seen live.** With SDK 0.3.341, the first message of a Claude-runtime chat (Haiku 5.5) ended with:

> Claude Code offered tools Cypher did not ask for: mcp__claude-artifacts__copy_asset, … (41 tools) … The session was not started.

Screenshot: `docs/development/runtime-upgrade/1-sdk-0.3.341-claude-chat-refused.jpg`.

**Cause.**
- The driver asks for the built-in `Artifact` tool: `BUILTIN_TOOLS` in
  `pi-runtime/claude-driver/driver.ts:41`, with `CLAUDE_CODE_ARTIFACT=1` set in its env.
- CLI 2.1.341, bundled in SDK 0.3.341, no longer has a built-in `Artifact` tool. It starts a
  *dynamic MCP server*, `claude-artifacts`, with 41 tools instead. Its `sdk.d.ts` now says that ask
  rules reach "the Artifacts server's tools" under the name `Artifact`.
- The driver's allowlist (`pi-runtime/claude-driver/mapper.ts:184`) correctly refuses tools it
  did not ask for.

**A/B probe.** `query()` was run with the driver's exact tool options, on the same Mac and the same
Claude sign-in, and stopped at the `init` message:

| SDK / CLI | tools in `init` | MCP servers |
|---|---|---|
| 0.3.321 / 2.1.321 | 5: `Artifact, Glob, Read, WebFetch, WebSearch` | none |
| 0.3.341 / 2.1.341 | 45: `Glob, Read, WebFetch, WebSearch` + 41 `mcp__claude-artifacts__*` | `claude-artifacts` (dynamic, connected) |

**Why the tests did not catch it.** `claude-driver/driver.staged.test.mjs` passed on 0.3.341
(58/58 staged). Its "real SDK adapter over every tool" leg runs without a claude.ai sign-in, so
the CLI never enables Artifacts and the server never appears. Only a signed-in run shows the
change.

**What moving to 0.3.341 needs** (a later step; owner decisions marked):
1. Decide which `claude-artifacts` tools a Cypher chat may use. Today it is one `Artifact` tool;
   now there are publish, read, delete, comments, db, assets and more (**owner decision**).
2. Allow those tools by name in the driver, and drop `Artifact` from `BUILTIN_TOOLS`.
3. Give them permission rows: `policy/` kinds, the card, and `ArtifactComments`/`ArtifactData`
   in `DISALLOWED_TOOLS`, which no longer name anything.
4. Add tool-display rows in `protocol/vectors/tool-display-v1.json` for both clients.
5. Add a staged test that runs signed in, or fakes an `init` carrying the MCP server.

Other `sdk.d.ts` changes from 0.3.321 to 0.3.341 were skimmed. None is breaking for what the
driver imports (`query`, `tool`, `createSdkMcpServer`, `getSessionMessages`):
- `setPermissionMode` now returns a response object;
- `PermissionDecisionClassification` gains `'config'`;
- new hook events (`Interrupt`, `PreSkillShellCommand`);
- `SandboxSettings` now derives from a "published" schema.

### Node 24.24.0

- `pi-runtime/release.json` `nodeVersion` and `.node-version` both say 24.24.0. CI's `setup-node`
  reads `.node-version`, and `scripts/ci/test_release.py` checks that the two match (73/73 OK).
- **No checksum table exists in the repo.** `scripts/package-pi-runtime.sh` copies the Node that
  runs it, and refuses any other version. `scripts/check-linux.sh` downloads Node without a
  checksum. So nothing in the repo had a checksum to update.
- For the record, from `https://nodejs.org/dist/v24.24.0/SHASUMS256.txt`:
  - `node-v24.24.0-darwin-arm64.tar.gz` `a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14`
    (downloaded, and verified with `shasum -a 256`)
  - `node-v24.24.0-linux-x64.tar.xz` `e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17`
  - `node-v24.24.0-linux-arm64.tar.xz` `1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31`
- Local Node 24.24.0 lives only in this session's scratch directory (darwin-arm64, checksum
  verified). Nothing was installed system-wide. Whoever packages next needs 24.24.0 on PATH.
- Historical mentions of 24.19 were left as they are: release notes, design-doc logs,
  `prototypes/claude-runtime/`, and replay fixtures that quote old command lines.

### `release.json` version: proposal, file unchanged

- `1.5.2.7` is already released: tag `pi-runtime-v1.5.2.7`, shipped with Cypher 0.4.11.
- This tree's bundle differs from it, so it must not be published as 1.5.2.7.
- The version scheme is `<Pi version>.<revision>` (`piVersion` 1.5.2, and earlier 0.85.1.x).
  The planned Pi step moves Pi to 1.10.0, which makes the next number **`1.10.0.1`**.
- `cypher/agy-round-4`'s 1.5.2.8 then becomes moot: that branch has to rebase onto whatever lands
  first.
- If this tranche were ever released alone, before the Pi step, it would be 1.5.2.8 if it lands
  before agy-round-4, otherwise 1.5.2.9.
- None of these is clearly right yet, so the file still says 1.5.2.7.
- The local stage was built as **1.5.2.9** (`PI_RUNTIME_VERSION` equivalent). That avoids the
  released number and agy's number.

### Staging route

**Route (a) stalled.** `scripts/package-pi-runtime.sh` stalled on an approval: the installed
app's stale "always asks" ledger rule. The orchestrator stopped it, and nothing was built.

**Route (b) was used**, in its "build the stage fresh" form. Nothing was cloned from agy-round-4,
so no agy-only file can be in the stage.
- A scratch script, `build-stage.sh`, runs the staging part of the packaging script (lines 44–242
  at `4c161395`) into a new directory:
  - the same file copies;
  - `npm ci --omit=dev --ignore-scripts` with Node 24.24.0;
  - the four patch scripts run directly, as the packaging script runs them;
  - `bin/node` copied from Node 24.24.0, the npm CLI copied, the `bin/pi` and `bin/npm` wrappers,
    `defaults/settings.json`;
  - `runtime.json`, written by the script's own pinned-vs-installed check.
- Differences from the packaging script:
  - no pruning of other platforms' binaries (`npm ci` installs only darwin-arm64 optional packages
    anyway) and none of docs/tests/maps;
  - no archive;
  - the script's tests were run by hand, listed below.
- The stage used by every result below: `target/package/stage-b/cypher-pi-runtime-1.5.2.9-macos-arm64`
  (SDK 0.3.321).
- An earlier stage with SDK 0.3.341, `target/package/cypher-pi-runtime-1.5.2.9-macos-arm64`, is
  left on disk.

### Gates (exact counts)

Unless stated otherwise:
- every result is on HEAD `73857c49`, with SDK 0.3.321 and the other pins new;
- `PI_*`/`CYPHER_*` variables of this agent's own session were removed from the env (they point at
  the installed Runtime);
- Rust gates are on HEAD.

| Gate | Result |
|---|---|
| `npm ci && npm test` (Node 24.24.0, normal PATH) | **667 tests: 666 pass, 0 fail, 1 skip**. The skip is "isolated Runtime provider lifecycle", which needs `PI_PACKAGE_DIR`; that file was run against the stage separately: 6/6 |
| `npm test` at main `7a9ecc93` (baseline, Node 24.19.0) | **667/667** |
| `npm test` with SDK 0.3.341 (`4c161395`, unscrubbed env) | 667/667 |
| `npm run test:staged` against stage-b (outside the sandbox) | **58/58** |
| `npm run test:staged` against the SDK 0.3.341 stage | 58/58 (twice, unscrubbed and scrubbed); see the blocker above for why that means little |
| `scripts/ci/pi-runtime-smoke.mjs` on stage-b, and on the 0.3.341 stage | passed, passed |
| `provider-service.test.mjs` with `PI_PACKAGE_DIR` and `CYPHER_PROVIDER_HELPER` from the stage | 6/6 (stage-b; also 6/6 on the first stage) |
| `crates/harness/src/pi/engine-client.test.mjs` with the stage's Pi | 1/1 (stage-b; also 1/1 on the first stage) |
| `cypher-harness` (lib, `claude`, `mock`, `pi`, `shell_env_resolution`) | **118 + 20 + 6 + 74 + 1 = 219 pass, 0 fail** |
| `cypher-engine` lib | **546 pass, 0 fail, 2 ignored** |
| `cypher-engine` `it` | 428 pass and 7 fail in the sandbox, all pty/FSEvents/daemon tests. Those 7 rerun outside the sandbox: pass (27 tests matched the filter). Total **435 pass, 0 fail, 5 ignored** |
| `cargo fmt --all --check` | clean |
| `cargo clippy -p cypher-harness -p cypher-engine --all-targets -- -D warnings` | clean (exit 0, 0 warnings) |
| `python3 -m unittest test_release` (`scripts/ci/`) | 73/73 OK |

No Rust source changed in this step; the Rust gates confirm that the runtime package is
consistent with the engine and harness.

### Live smoke (own dev instances, one-shot launchd jobs)

**Setup.**
- Instances `runtime-upgrade`, and later `runtime-upgrade-b`, ran as launchd jobs
  `dev.cypher.runtime-upgrade[-b]`, from plists in `target/runtime-upgrade/`.
- `CYPHER_HARNESS=pi`, and `CYPHER_PI_RUNTIME_DIR` pointed at the stage.
- Permission control was turned **on** over the engine's RPC with `SetPiPermissionSettings`
  (`enabled: true`; escalate, network, externalWrite and sensitiveRead set to `ask`), and read back
  with `GetPiPermissionSettings`. No file under the instance's data dir was written by hand.
- Chats were created with `Mutate createSpace/createChat` (project folder
  `target/runtime-upgrade/live-project`) and driven through `dev-instance.sh drive`.

| Check | Status |
|---|---|
| Claude-runtime chat starts and answers, SDK 0.3.341 | **SEEN: fails** ("offered tools Cypher did not ask for"), screenshot 1. This is why the SDK was kept |
| Claude-runtime chat starts and answers, SDK 0.3.321 + new pins + Node 24.24.0 | **SEEN: answers** ("pong-runtime", claude-haiku-5-5), screenshot 2 |
| Pi chat answers | **not seen**. The instance has no Pi-native provider signed in (only the Claude subscription). Pi itself started and listed models on `runtime-upgrade-b` (no "pi exited" in its log). Covered by tests only: RPC smoke, staged suite |
| `bash` runs and shows its permission card | **not seen**. On the Claude runtime the `curl` Bash call hangs before any card or child process, for over 2 min (screenshot 3). The process tree has no Landstrip or curl child, so it waits inside the driver's permission hook. Project memory records **the same hang** on the `perm-card-2` launchd rig with the old pins, so it is probably not from this upgrade; **not proven**, since no baseline instance was run side by side. Covered by the staged permission suite (real Pi, real Landstrip, approval dialogs) |
| A file tool writes a file | **not seen**: the message queued behind the hung turn. Covered by tests (staged permission suite) |
| Web search / codemode | **not seen**: same reason. Covered by tests (`web-search.staged.test.mjs`, codemode unit tests) |

**Rig pitfall (mine, not the upgrade's).** Pointing one instance's `CYPHER_PI_RUNTIME_DIR` at a
second stage directory with the same version number (1.5.2.9) made activation *append* the new
stage's nine extension paths to the agent `settings.json`. The old ones stayed, so every Cypher
extension loaded twice and Pi exited ("Pi's models couldn't be listed … pi exited before
responding"). A fresh instance fixed it. Production is not affected: the installed app always uses
the stable `current/` path. Still, activation does not drop extension paths from another runtime
root when an externally managed runtime dir moves.

Screenshots are in `docs/development/runtime-upgrade/`:
- `1-sdk-0.3.341-claude-chat-refused.jpg`
- `2-sdk-0.3.321-claude-chat-answers.jpg`
- `3-claude-bash-hangs-before-card.jpg`

### Leftovers (not deleted, as the brief asks)

- **Stages:**
  - `target/package/cypher-pi-runtime-1.5.2.9-macos-arm64` (SDK 0.3.341, ~610 MB)
  - `target/package/stage-b/cypher-pi-runtime-1.5.2.9-macos-arm64` (SDK 0.3.321, ~600 MB)
- **`pi-runtime/node_modules`:** from `npm ci`, ignored by git.
- **Instance data:**
  - `~/.cypher-development/local-engine-runtime-upgrade`
  - `~/.cypher-development/local-ui-runtime-upgrade`
  - `~/.cypher-development/local-engine-runtime-upgrade-b`
  - `~/.cypher-development/local-ui-runtime-upgrade-b`

  Both instances are stopped and their launchd jobs booted out.
- **Rig files:** `target/runtime-upgrade/` (both plists, launchd logs, the `live-project` folder
  with one README file).
- **Scratch:** Node 24.24.0, the `npm pack` tarballs, a `git archive` of main used for the baseline
  `npm test`, logs, and the `build-stage.sh` / `probe-init.mjs` / `rpc.sh` / `drive.sh` helpers.
- **Disk:** `target/` is 5.2 GB (the two stages are ~1.2 GB of it); free space on `/` was 13 GB at the end (16 GB at the start).

### Where the brief was wrong

- **"767 tests at main HEAD".** Main `7a9ecc93` has **667** `npm test` tests (run here: 667/667).
- **"Agent SDK 0.3.321 → 0.3.341" as a low-risk pin.** It is not low-risk. 0.3.341 removes the
  built-in `Artifact` tool the Claude driver asks for, and every signed-in Claude-runtime chat then
  refuses to start. It was reverted.
- **"wherever packaging fetches and verifies Node … checksums tables".** Packaging neither fetches
  nor verifies Node. It copies the Node that runs it. There is no checksum table anywhere in the
  repo. The only Node pins are `pi-runtime/release.json` and `.node-version`.
- **"Prefer (a)".** Route (a) stalled on an approval, which the brief foresaw, and was abandoned.
- **"Read how `test:staged` locates the stage (env var)".** It is `CYPHER_PI_RUNTIME_STAGE`.
- **The shell environment.** It carries this agent's own session variables (`PI_PACKAGE_DIR`,
  `PI_CODING_AGENT_DIR` pointing at the *installed* Runtime, and `CYPHER_*`). An unscrubbed
  `npm test` silently runs one provider test against the installed Pi. All final counts above are
  from scrubbed runs.
- **The permission-card check is not a reliable smoke on a launchd-run Claude instance.** The
  `curl` Bash call hangs there before any card, as memory already recorded for `perm-card-2`. The
  brief assumed the check would work.

### Not done in step 1

- The Agent SDK bump (blocked; see above).
- A live Pi-model chat (no Pi provider is signed in on dev instances).
- The live Bash card, file write and web search (hang above).
- A side-by-side baseline instance to prove the Bash hang predates this branch.
- Packaging through `scripts/package-pi-runtime.sh` itself (stalled), and therefore no `.tar.gz`
  archive or metadata. The staged tests were run by hand instead of by the script; the script's
  extra unit runs are already part of `npm test`.

One process slip: a `cd` with the worktree's absolute path, which contains `.cypher`, appeared in
one sandboxed command line. It was harmless and needed no approval, but the brief asked for none.

## Step 2 — Pi 1.10.0 + Landstrip 0.23.1 (2026-12-12)

Branch `cypher/runtime-upgrade-pi`, rebased onto step 1's `8e617c71` (Claude Agent SDK stays
0.3.321). Commit only.

### Result in one paragraph

Pi (`pi-coding-agent`, `pi-ai`, `pi-codemode`, `pi-tui`) is at 1.10.0 and Landstrip at 0.23.1,
with `@landstrip/landstrip-api` 0.23.1 added. The Pi side was easy: every patch still applies
(one anchor reworked), every Pi import Cypher uses still exists, and none of the breaking changes
in Pi 1.6–1.10 touch Cypher. The Landstrip side was not. **Landstrip 0.23.1 as a drop-in would
have switched permission control off on every Mac without any test failing in `npm test`**:
`landstrip doctor` now answers with a NUL-terminated Varlink reply, the Runtime read that as
"doctor failed", and an unavailable sandbox means "Commands and file tools run without
restrictions". The staged permission suite caught it (14 of 17 failed, secrets readable). Both
parsers (Runtime and desktop) now read both shapes. Landstrip's filter proxy also moved to
another package and stopped refusing private/loopback destinations; Cypher now keeps that
refusal itself. All gates are green. Live, a Pi chat (on a local scripted gateway) ran sandboxed
`bash`, had the `.env` read and an outside write blocked, showed and obeyed a denied escalation
card, wrote a file and ran codemode; a Claude-runtime chat answered. Releasing this needs a new
desktop **and** `minimumCypherVersion` raised to it (see below).

### Versions as pinned (re-checked with `npm view` on 2026-12-12)

| Package | Was | Now | Newest on npm |
|---|---|---|---|
| `@earendil-works/pi-coding-agent`, `pi-ai`, `pi-codemode`, `pi-tui` | 1.5.2 | **1.10.0** | 1.10.0 (published 2026-12-11, the day before) |
| `@landstrip/landstrip` | 0.18.38 | **0.23.1** | 0.23.1 (2026-12-10) |
| `@landstrip/landstrip-api` | — | **0.23.1** (new) | 0.23.1 |

Transitive moves of note: `pi-agent-core`, `pi-mcp`, `pi-schema`, `pi-telemetry` 1.10.0;
`@google/genai` 2.21.0 → 3.6.1; `openai` 7.19.0 → 7.59.0; `cross-spawn` 7.1.2 and `minimatch`
11.0.9 (security fixes Pi took in 1.8.0); `undici` 8.12.4. `landstrip-api` brings `picomatch`
4.0.7 and its own `ipaddr.js` 2.5.0.

- The lock was regenerated from step 1's with `npm install --package-lock-only
  --legacy-peer-deps=false`, as step 1 found necessary. A first pass with the repo's
  `legacy-peer-deps=true` dropped `@modelcontextprotocol/sdk` and its tree. Observation:
  neither step 1's stage nor mine has `@modelcontextprotocol/sdk` installed after
  `npm ci --omit=dev` (the `.npmrc` keeps peers out), so the lock entry changes nothing in the
  bundle today.
- **Node 24.24.0 satisfies every package's `engines.node`**: all 136 installed packages were
  checked with semver. Pi's are `>=22.19.0`, Landstrip's `>=18`.
- `scripts/ci/test_release.py` lists the Runtime's non-Pi dependencies; `@landstrip/landstrip-api`
  was added there (73/73 pass). The runtime manifest's `plugins` rule (a `pi` object in
  package.json) leaves it out, as it should.

### Build-time patches

| Patch | Outcome | Why |
|---|---|---|
| `pi-ai-response-model.mjs` | **kept, reworked** | pi-ai 1.10.0's shared Responses stream still never reads `response.model` (it records `responseModel` for Anthropic and Chat Completions only). `finalizeResponse` gained `appendReasoningRemovals(output, response.input_transformations);` (1.6.0's reasoning-drop notices), so that anchor now includes the line. Behaviour unchanged. `response-model.staged.test.mjs` 3/3. |
| `pi-coding-agent-cwd-context-files.mjs` | **kept**, version bump only | 1.10.0 still walks every ancestor for AGENTS.md/CLAUDE.md. Its one change there is de-duplicating by real path (#13004), not a setting for the walk. Both anchors (unbundled `resource-loader.js` and the bundle chunk, now `chunk-A6IMDCBN.js`) apply. `context-files.staged.test.mjs` 6/6. |
| `pi-coding-agent-grep-spawn-hook.mjs` | **kept**, version bump only | `grep.js` 1.5.2 → 1.10.0 differs only in the `glob` description; there is still no spawn hook upstream. Permission suite: grep through Landstrip passes. |
| `pi-codex-tools-permissions.mjs` | **unchanged** | Targets pi-codex-tools 0.4.2 (step 1). The only Pi internal it relies on is the `builtin:<name>` `sourceInfo.path` prefix, which `source-info.js` still exports unchanged in 1.10.0. apply_patch staged test passes. |

No patch was dropped: none of the four behaviours is upstream yet. Every patch is idempotent
(a second run reports "already applied").

### Pi API changes that hit Cypher, and the fixes

- **Imports.** A script listed every named value import Cypher takes from `@earendil-works/*`
  (pi-coding-agent 9, pi-ai 3, pi-codemode 4) and imported them from 1.10.0. All present.
- **Breaking changes listed in Pi's CHANGELOG 1.6.0–1.10.0.** None is used by Cypher. A grep for
  each found nothing: `render()` arrays (1.6.0), `showCacheMissNotices` (1.6.1), telemetry
  settings (1.7.0), `getShellConfig` command transport, `SessionManager.open` session dir,
  `openrouter-images` (1.8.0), codemode `reachesTools` (1.10.0).
- **Tool texts Pi owns.** The permission extension's checked `find`/`grep`/`bash` take parts of
  their definitions from Pi's built-ins. Pi changed find's and grep's glob wording (with 1.6.0's
  relative find patterns) and added `full_output_error` to bash's output schema (1.6.1).
  `pi-registrations.staged.test.mjs` compared these with a 1.5.2 snapshot. It now checks those
  fields against the staged Pi's own `create*ToolDefinition`, and the rest still byte for byte
  (table `FROM_PI_SINCE`).
- **`read` and the Claude driver.** Pi 1.6.0 moved read's image check to the request, so a tool
  context whose `model` lacks `input` no longer throws. `driver.staged.test.mjs` had pinned the
  old failure as a regression guard. It now asserts the read succeeds. The driver still sends
  `input`.
- Behaviour changes that Cypher inherits without code changes: find patterns are now relative to
  the search directory (1.6.0); the system prompt has a `model` section (1.9.1) and a `codemode`
  section (1.9.0); codemode `inlineBudget` defaults to 0 (1.9.0). `file-references.staged`, the
  codemode tests and the live codemode call pass with them.

### Landstrip 0.18.38 → 0.23.1: what changed and what Cypher does now

Sources: the npm package diff and the GitHub releases 0.18.39–0.23.1 (`gh api`).

1. **`@landstrip/landstrip` lost its JS API (0.18.39, "Rename @landstrip/landstrip to
   @landstrip/landstrip-api").** Only `binaryPath()` remains. `./proxy`, `./shared` and the
   types moved to `@landstrip/landstrip-api`. `policy/sandbox.ts` now requires
   `@landstrip/landstrip-api/proxy`. Without this, `startFilterProxy` throws and is caught, so
   the filtered network silently goes offline.
2. **`landstrip doctor` changed shape (0.20 "Fold capabilities into doctor report", the Varlink
   CLI).** 0.18.38 printed `{"ok":true,"platform":"macos","implementation":"seatbelt"}`. 0.23.1
   prints `{"parameters":{"available":{…},"ok":true,"platform":"macos","supported":{…}}}`
   **followed by a NUL byte**, with no `implementation`. Both the Runtime (`sandbox.ts`
   `doctor`) and the desktop (`crates/engine/src/pi/permissions.rs` `doctor`) parsed the last
   line as JSON and read a top-level `ok`. Both now go through one parser per side
   (`parseDoctorReport`, `doctor_report`): NUL stripped, `ok` from either level, an `error` reply
   never ok, and `implementation` from the report or else the platform (macOS → seatbelt). The
   shared vector `protocol/vectors/landstrip-doctor-v1.json` (8 cases, including 0.23.1's
   verbatim reply with its NUL) is tested on both sides.
   - **Proof that it mattered:** the first staged run on 0.23.1 with the old parse failed 14 of
     17 permission e2e tests. Among them, `cat .env` returned `API_TOKEN=hunter2` and
     `GITHUB_TOKEN` reached the command. That is permission control off, failing open.
3. **The filter proxy no longer refuses private or loopback destinations.** 0.18.38's
   `resolveProxyEndpoint` refused any host that was, or resolved to, 0/8, 10/8, 100.64/10,
   127/8, 169.254/16, 172.16/12, 192.0.0/24, 192.168/16, 198.18/15, multicast/reserved, `::`,
   `::1`, fc00::/7, fe80::/10 or ff00::/8 (after asking the domain gate). The 0.23.1 api's
   `resolveProxyEndpoints` connects to whatever DNS returns. Measured with the raw 0.23.1 proxy
   and an always-yes gate: `CONNECT 127.0.0.1:<port>` gives
   `200 Connection Established … reached`.
   - **Where Cypher relies on it.** Only in the opt-in filtered network mode
     (`network.mode: "filtered"`; the default is `open`). There the sandbox allows only the proxy
     port, so the proxy is the command's only way out. A domain the owner or the judge approved
     (or a literal IP shown on the card) could otherwise reach the LAN or 169.254.169.254.
     Direct loopback is a separate matter: it is governed by `allowLocalBinding` (the
     `localBinding` setting), not by the proxy.
   - **Guard.** `sandbox.ts` `startFilterProxy` wraps the gate: it asks Cypher's
     `isDomainAllowed` first (same order as before, so the same cards appear), then refuses a
     host that is, or resolves to (`dns.lookup`, all addresses), a non-public address. The list
     is 0.18.38's, plus IPv4-mapped IPv6.
   - **Residual gap.** The proxy resolves again after our check, so DNS rebinding between the
     two lookups is possible. 0.18.38 connected to the address it had checked; this guard
     cannot.
   - **Tests.** `isPublicAddress` has a unit test. The new
     `extensions/cypher-permissions-proxy.staged.test.mjs` drives the staged proxy:
     `127.0.0.1`, `localhost` and `[::1]` all get `403` and never reach the target, with the
     domain gate asked first. It is in `test:staged` and in the packaging script.
4. **New macOS policy controls (0.20.0):** `macos.allowMachLookup`, `allowAppleEvents`,
   `allowPty`, `allowTrustd`. Unix sockets are now enforced under `allowNetwork` too.
   - Cypher's policy sets none of the new keys. Their defaults were not read in source.
   - The staged permission suite (real Landstrip: curl through the proxy, `ssh`, git in a
     worktree) and the live check (sandboxed `bash`, curl after approval) still pass.
   - **I did not run a side-by-side old/new binary probe of Mach/AppleEvents/PTY/keychain
     behaviour.** The probe script stalled on an approval and was dropped on the orchestrator's
     instruction. Commands that use osascript, `security`, a pty or trustd inside the sandbox may
     behave differently than on 0.18.38; **not verified**.
5. Other notes. The npm wrapper now refuses a binary outside the official packages; the
   Runtime's layout meets that. The README now says the native binaries are LGPL-2.1-or-later and
   the npm package Apache-2.0; the 0.19.0 release notes say "relicense under LGPL-3.0-or-later",
   so the licence of the native binary should be checked before release (**not resolved here**).
   The binary path `npm/node_modules/@landstrip/landstrip-darwin-arm64/bin/landstrip`, which the
   desktop runs, is unchanged.

### Old desktop + new Runtime, and `minimumCypherVersion`

- **An old desktop (0.4.11/0.4.12) with Runtime 1.10.0.1 reads the sandbox as unavailable.** Its
  `doctor()` runs the Runtime's `landstrip doctor` and `serde_json`-parses the last stdout line.
  0.23.1's line ends in a NUL (a parse error), and has no top-level `ok` anyway. So
  `sandbox_available = false`.
  - **Settings** then shows "Permission control is unavailable on this device … Commands and file
    tools run without restrictions". That is false: the Runtime itself, with the fixed parser,
    enforces.
  - **Workspace bots refuse to run**: `crates/engine/src/bots/work.rs` requires
    `sandbox_available` and errors "the OS sandbox does not work here".
  - So it **fails closed for bots and misreports in Settings**. Chats do not fail open, because
    enforcement is the Runtime's decision.
  - Evidence: the code path, plus the same parse failing in the Runtime's copy of the old logic
    (the 14 staged failures). I did **not** run an old desktop binary against the new Runtime.
- **A new desktop with an old Runtime (1.5.2.x)** reads the flat report (vector cases 1–2).
- **Seen live:** this branch's desktop with the new Runtime reported
  `{"sandboxAvailable":true,"implementation":"seatbelt"}` (`GetPiPermissionSettings`).
- **Therefore `minimumCypherVersion` must move** to the first desktop release that contains
  `5d37dcd4` (0.4.13 if that is the next one). I left the file at 0.4.11 because the workspace
  version is still 0.4.12: a 0.4.13 minimum would make this branch's own dev builds refuse the
  Runtime when installed through the manifest. Set it in the release commit together with the
  desktop version bump.
- **Release order:** desktop (with `5d37dcd4`) first, then Runtime 1.10.0.1. iOS is not affected.

### Version scheme

`release.json` is now **1.10.0.1**: `<Pi version>.<Cypher counter>`, the counter restarting at 1
for a new Pi. The engine compares Runtime versions numerically part by part
(`cypher_update::version_newer`: `[1,10,0,1] > [1,5,2,x]`), so it sorts above every 1.5.2.x,
including agy-round-4's 1.5.2.8. That branch must rebase onto whichever lands first.

### Gates (exact counts; `PI_*`/`CYPHER_*` of this agent's session scrubbed for every run)

| Gate | Result |
|---|---|
| `npm ci && npm test` (Node 24.24.0) | **669 tests: 668 pass, 0 fail, 1 skip**. Step 1 had 667/666/1 skip; +2 are the new doctor-vector and public-address tests. The skip is the provider lifecycle test that needs `PI_PACKAGE_DIR`; it runs 6/6 against the stage below |
| `npm run test:staged` (stage2, outside the sandbox) | **58/58**, before the proxy test was split into its own file |
| `extensions/cypher-permissions-proxy.staged.test.mjs` (new, in the sandbox) | **1/1** |
| Every suite the packaging script runs, one by one (33 runs) | all green. smoke pass; provider-service 6/6; engine-client 1/1; model-service 8/8 + staged 1/1; subagent tools 27/27; goal 6/6; ask-user 63/63; subagents.staged 8/8; response-model 3/3; context-files 6/6; web-search 3/3; translation 83/83; fast-mode 18/18; codemode 12/12; permissions 114/114; replay 2/2; host 2/2; file-references 4/4 + staged 3/3; **permissions.staged 17/17 (outside the sandbox)**; pi-registrations 2/2; command-templates 2/2; **policy-calls 3/3**; mapper+driver 29/29; claude subagents 6/6; driver.staged 5/5; modes 14/14; chat-modes 8/8; models.staged 2/2; claude-one-off 5/5 + staged 2/2; mcp-login 1/1 |
| `cypher-harness` (lib, claude, mock, pi, shell_env_resolution) | **118 + 20 + 6 + 74 + 1 = 219 pass, 0 fail** |
| `cypher-engine` lib | **547 pass, 0 fail, 2 ignored** (+1: `landstrip_doctor_reports_read_in_both_shapes`). One failure in the sandbox (`instance_lock` holder probe); both `instance_lock` tests pass outside |
| `cypher-engine` `it` | 428 pass and 7 fail in the sandbox: repos/terminals pty tests, `terminal_stream_proxies_over_the_relay`, `bots::topics::hard_size_rolls_at_turn_end`. Rerun outside: 27/27 of the filter pass. Total **435 pass, 0 fail, 5 ignored** |
| `cargo fmt --all --check` | clean |
| `cargo clippy -p cypher-harness -p cypher-engine --all-targets -- -D warnings` | clean |
| `python3 -m unittest test_release` | 73/73 |

The full permission suite was last run outside the sandbox, 17/17, before the proxy test was
split off; the split moved no assertions. **That run is the gate for the permission suites.** An
attempt to re-run it after the split was stopped: it now always asks the away owner, because it
touches `~/.ssh` (fake key under a scratch HOME) and `node:net`.

### Staging

As in step 1: a fresh stage from a scratch copy of step 1's recipe (`npm ci` on Node 24.24.0, the
four patches run directly), at `target/package/stage2/cypher-pi-runtime-1.10.0.1-macos-arm64`.
The packaging script was not run.

### Live check (own instance `runtime-upgrade-pi`, launchd `dev.cypher.runtime-upgrade-pi`, stopped and booted out)

**Setup.**
- Desktop built from this branch (`CARGO_TARGET_DIR` = step 1's target).
- `CYPHER_PI_RUNTIME_DIR` = stage2.
- Permission control turned on over RPC with `SetPiPermissionSettings` (all approvals `ask`).
- **A Pi model without the owner's secrets:** a NewAPI gateway saved with `SavePiProvider`
  (key `not-a-secret`) against a local scripted OpenAI-compatible server. It serves the Responses
  API, which Pi picks for an `openai` endpoint: a user line `TOOL <name> <json>` becomes that
  tool call, a tool result gets echoed back. The server is in `target/runtime-upgrade-pi/` (not
  committed).

| Check | Status |
|---|---|
| Pi chat answers | **seen**: "pong (fake model)", labelled fake-model |
| Desktop reads the new doctor | **seen** (RPC): `sandboxAvailable: true`, `seatbelt` |
| `bash` in the project | **hung at first** (screenshots `step2-4…`, `step2-4b…`). The chat's Pi stopped answering liveness probes. **Seen running** (`step2-5…`) once `ac73f7a9`'s `discover.ts` was dropped into the stage only, not committed: "made-in-sandbox", cwd = the project |
| `.env` read and write outside the project denied | **seen** (`step2-6…`): `cat .env: Operation not permitted`, `../outside.txt: Operation not permitted`, "1 blocked" |
| Escalated network command asks, and denial holds | **seen**: card "Run curl outside the sandbox", Requested by Pi · fake-model (`step2-7…`). Denied: "1 denied", curl never ran (`step2-8…`) |
| File tool writes | **seen**: `write` → note.txt with the expected content (`step2-9…`) |
| Codemode runs | **seen**: a script read note.txt back through `tools.read` (`step2-9…`) |
| Subagent starts and returns | **started, did not return an answer** (`step2-10…`): "Subagent reviewer errored: harness protocol error: pi selected thinking level off instead of requested xhigh". The reviewer profile asks for xhigh. The fake model has no reasoning, so Pi clamps to off, and the harness's strict check (`crates/harness/src/pi/session/setup.rs`) refuses. That is a rig limit (titles hit the same check with "minimal"). Not compared with 1.5.2. `subagents.staged` 8/8 covers subagents on the real Pi |
| Claude runtime starts | **seen**: "pong-runtime" from Claude Haiku 5.5 (`step2-11…`) |

**The `bash` hang is pre-existing, and its cause is now pinned.**
- A 1-second `sample` of the hung chat's Pi showed one libuv worker blocked in `opendir` →
  `open`. That is the macOS privacy-consent block under `~/Library` that `ac73f7a9` ("the
  sensitive-file walk without ripgrep is asynchronous and time-bounded", on unmerged
  `cypher/agy-round-4`) root-caused.
- On main the walk is synchronous, so Pi's event loop froze: the liveness probes went
  unanswered.
- With `ac73f7a9` in the stage, the call completes after the walk's bound (~1 min the first
  time), and later calls are instant.
- `policy/discover.ts` is not touched by this upgrade. This is very likely the same hang step 1
  saw on the Claude runtime and memory records for `perm-card-2`.
- **Recommendation:** land `ac73f7a9` on main independently of the agy work.

### Where the brief was wrong

- **"Landstrip … verify the policy still blocks network, outside writes and sensitive reads."**
  The policy was fine. What broke was **detecting** the sandbox: 0.23.1's doctor output silently
  disabled permission control. And `npm test` (667/669) passes with that defect in place. Only
  the staged suite catches it.
- **"Upgrade `@landstrip/landstrip` 0.18.38 → 0.23.1" as one pin.** It is two packages now; the
  proxy Cypher uses is in `@landstrip/landstrip-api`.
- **"`policy-calls.staged.test.mjs` and the permission suites are the gate."**
  `policy-calls.staged` passed even with the broken doctor parse (3/3 on the first stage). Only
  `cypher-permissions.staged` caught it.
- **"Expect real work: the four build-time patches."** They were the easy part: three version
  bumps and one changed anchor line.
- **"Main and step 1 give 667."** True for `npm test`, but step 1's 667 has 1 skip, not 667
  passes, in a scrubbed environment.
- **"Does `minimumCypherVersion` (0.4.11) move?"** It must move, but not in this commit; see
  above. The desktop is also a required release, not an optional one.
- **"Reuse step 1's built app binary if Rust didn't change."** Rust had to change (desktop
  `doctor()`), so the desktop was rebuilt.
- **"A subagent starts and returns" on a provider-less dev instance.** Not possible with a
  non-reasoning stand-in model, because of the harness's strict thinking-level check.
- Pi 1.10.0 was published the day before this step; nobody else has run it yet.

### Not done / unverified

- Old desktop binary against the new Runtime: inferred from code, not run.
- Landstrip's new macOS controls (Mach, Apple Events, PTY, trustd) were not probed old vs new.
- The proxy guard has a DNS-rebinding window.
- The new proxy staged test was run in the sandbox (1/1). The full permission suite was not rerun
  after the split (it needs an owner approval).
- No live subagent answer. No live web search.
- The Landstrip licence wording (LGPL-2.1 vs LGPL-3.0) is unresolved.
- No archive (`.tar.gz`) was built; the packaging script was not run.
- The `bash` hang fix (`ac73f7a9`) is not on this branch.

### Leftovers (nothing deleted)

- `target/package/cypher-pi-runtime-1.10.0.1-macos-arm64` (616 MB). This is the first stage,
  with the old SDK and a hand-patched `sandbox.ts`. Do not use it.
- `target/package/stage2/…` (625 MB). Its `policy/discover.ts` was restored to this branch's.
- `target/runtime-upgrade-pi/`: plist, fake gateway, helpers, logs.
- `target/debug` is a symlink to step 1's target.
- Instance data under the development data dir `local-engine/ui-runtime-upgrade-pi`.
- Disk free 12 GB.

Process notes:
- A few read-only lines (`ls`/`tail` of the instance's logs, `sample` of its Pi) named the
  development data dir, whose name contains `.cypher`, in the command itself. They ran without
  any approval.
- One probe script (`ls-probe.sh`, from the scratch dir, outside the sandbox) sat ~45 min on an
  owner approval before the orchestrator stopped it. It was not retried.
