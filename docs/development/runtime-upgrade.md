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
