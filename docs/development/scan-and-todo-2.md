# Scan and todo, rounds 2 and 3 (2026-12-12/13)

Branch `cypher/scan-and-todo-3` (round 2's `cypher/scan-and-todo-2` @ `c869010f`, from `cypher/scan-and-todo`
@ `1f553449`, on main `7a9ecc93`). Commit only: no push, PR, tag or version bump. Three items from the owner's
answers of 12 Dec. The live check produced two more changes: ripgrep line-buffered (committed), and
`ProcessType` for the engine daemon. The second is **not on this branch** (it is an owner decision, see 2b).

Round 2 was cut off by an engine restart at 22:32 UTC on 12 Dec. Its Rust gates never finished, and its staged
run was stuck on an orphaned driver. Round 3 (13 Dec from 00:34 UTC, this worktree) did the following:
- brought this draft over;
- left `daemon.rs` out and saved its diff as `scan-and-todo-2/daemon-processtype.patch`;
- root-caused the orphan and fixed it (section 4);
- re-ran every gate;
- repeated the live check on a fresh instance, `sat3`.

## Summary

| # | What | Commit | Seen live | Tested |
|---|---|---|---|---|
| 1 | Claude driver sets `CLAUDE_CODE_ENABLE_TASKS=false` | `ca0a14b8` | **yes** (sat2, sat3): "Todo 3/3 done ✓", no env in the plist | driver unit test |
| 3 | ripgrep globs with a `/` rooted per root (deferred `**` patterns) | `ae720ef8` | no (no default pattern is deferred) | regression test, **fails before 3/3** |
| 2 | Pi's ripgrep fetched before the first index | `a216ac4d` | **yes** (sat2c, sat3; Claude host only): `agent/bin/rg` before the first index, which is ripgrep's; the first bash runs once it is written | unit + staged |
| 2a | ripgrep's file listing line-buffered | `c869010f` | **yes**: the index keeps its finds when stopped at 60 s | unit |
| 2b | engine daemon plist: `ProcessType Interactive` | **not committed: owner decision** (patch saved) | the key on hand-written dev plists only | plist test in the patch, not run |
| 4 | `driver.staged`: a failed start no longer leaves the driver running (round 2's hang) | `185c899f` | n/a | **fails before** (hangs, driver alive at 45 s), passes after |
| - | the 60 s cap itself | not fixed | **still hit**: unanswered consent prompts (owner: keep, option A) | - |

## 1. TodoWrite on the Claude runtime (`ca0a14b8`)

- **Change.** `pi-runtime/claude-driver/driver.ts`: the CLI env the driver builds (`options.env`, after
  `...process.env`) carries `CLAUDE_CODE_ENABLE_TASKS: "false"`. So the CLI offers TodoWrite, which feeds the
  live plan row (`acp-plan`, mapper.ts), instead of its Task tools.
- **It wins over the driver's own env.** A `CLAUDE_CODE_ENABLE_TASKS=true` in the driver's environment still gives `false`.
- **Tests** (`claude-driver/driver.test.mjs`):
  - "ready, then start sets the options §3 asks for" asserts the value;
  - a new test sets `true` in `process.env` and expects `false`.
  - 19/19.
- **Not in scope, not done:** mapping the Task tools onto the plan.
- **Seen live** (`sat2`, launchd, plist **without** the env this time):
  - A Claude Haiku 5.5 chat used TodoWrite, ran `pwd` and `ls`, and ended with the row "Todo 3/3 done" and a green ✓.
    Nothing spins after the turn. `scan-and-todo-2/1-todo-3-of-3-done.png`.
  - The same on `sat2c` ("Ran 2 commands · updated todos").
  - **Round 3, `sat3`.** Fresh instance, launchd one-shot, permission control on, no `CLAUDE_CODE_ENABLE_TASKS`
    in the plist. A Claude Haiku 5.5 chat was asked to plan 3 items with TodoWrite. It ended with
    "Ran 2 commands · updated todos", and expanded it shows the rows "Todo 3/3 done" ✓, "Run pwd" ✓, "Run ls" ✓.
    Nothing spins. Screenshot: `scan-and-todo-2/4-sat3-todo-3-of-3-done.png`.

## 3. Deferred `**` patterns and ripgrep's glob anchoring (`ae720ef8`)

- **The bug.** `core.ts` lists a deferred pattern (`<base>/x/**/y`) as `listMatching([relative(base, pattern)], [base])`.
  ripgrep anchors a glob containing `/` to *its working directory*, so `*/keys/**/*.pem` or `prod/**/*.pem`
  matched nothing (checked by hand first: from another cwd, `*/sec/*.key` and `a/**/*.key` give nothing, and
  `**<abs base>/*/sec/*.key` works). A deferred glob that starts with `**/` happened to work.
- **The fix, the same way as the exclusions.** In `listMatching` (`policy/discover.ts`), each glob containing
  `/` goes to ripgrep once per walked root as `**<root>/<glob>`, with the root escaped (`rootedGlob`).
  Slash-free globs are unchanged. The walk without ripgrep already read them relative to the root. The fix
  lives in the shared function, so the workspace and home globs (`**/…`) are rooted the same way. That is
  equivalent inside the root.
- **Regression test** `pi-runtime/policy/deferred-globs.test.mjs` (in `npm test`), with Pi's managed ripgrep;
  it skips when there is none:
  1. three deferred patterns (`<base>/*/keys/**/*.pem`, `<base>/prod/**/*.pem`, `<base>/p*/**/old/*.pem`):
     ripgrep finds what the walk finds, from a cwd that is not the base;
  2. a root named `odd [x] {y}*` with `keys/*.pem`: matched below that root, literally;
  3. through `Permissions.concretePaths` (ripgrep in the agent dir), a user's `permissions.json` pattern
     `<base>/*/keys/**/*.pem` puts each file into `sensitiveRead`.
- **Fail-before** (`discover.ts` from `HEAD` put back, `target/sat2/fail-before.log`): **3 of 3 fail**, each
  with ripgrep's result `actual: []`:
  ```
  ✖ deferred globs: ripgrep finds what the walk without it finds, from a working directory that is not the base
    AssertionError [ERR_ASSERTION]: ripgrep: …/vault 1/*/keys/**/*.pem   actual: []
  ✖ a root whose name has glob characters: a glob with a `/` under it is matched below that root, literally
    AssertionError [ERR_ASSERTION]: ripgrep   actual: []
  ✖ deferred globs through concretePaths (ripgrep in the agent dir): …
    AssertionError [ERR_ASSERTION]: denied: …/vault 1/prod/keys/a.pem
  ```
  After the fix: 3/3 pass.
- **Not seen live.** `DEFAULT_SENSITIVE` has no deferred pattern, so only a user's or a project's pattern
  reaches this path.

## 2. Pi's ripgrep before the first index (`a216ac4d`, `c869010f`)

### What changed

- **`piRipgrepFetch()`** (`discover.ts`) loads Pi's own tool manager from Pi's package dir
  (`$PI_PACKAGE_DIR/dist/utils/tools-manager.js`) and calls `ensureTool("rg")`. This is what Pi's `grep`
  tool calls on first use. So the source (ripgrep's GitHub releases), the offline switch (`PI_OFFLINE`) and
  the install dir (`<agentDir>/bin`, where `findRipgrep` looks first) are all Pi's. There is no new download
  source. The module is not in Pi's package `exports`, so a staged test pins it (below).
- **`ripgrepFor(agentDir, fetch, waitMs)`:**
  - uses the ripgrep `findRipgrep` finds, else `fetch`'s;
  - fetches once per agent dir and process; a failed fetch is not retried in that process;
  - waits at most `waitMs`; past that the fetch goes on, and a later call gets it.
- **`Permissions`** takes `fetchRipgrep` (`PermissionsInit`):
  - It starts the fetch when the Permissions are made, if Landstrip can sandbox.
  - `concretePaths` waits for it, up to `RIPGREP_FETCH_WAIT_MS` = 20 s, before the first index.
  - Both hosts pass Pi's: `extensions/cypher-permissions.ts` and `claude-driver/claude-host.ts`
    (`chatPermissions`). Tests pass none, so no test downloads anything.
- **`--line-buffered`** (`c869010f`), found live (below):
  - On a pipe, ripgrep block-buffers, and a short match list reaches the pipe only when it exits. A run
    stopped at the timeout lost every match.
  - Measured with real rg: first byte at exit (1044 ms) without the flag; at 510 ms of an 893 ms run with it,
    `--null` included.

### Tests

- `pi-runtime/policy/ripgrep-fetch.test.mjs` (in `npm test`). PATH is narrowed to `/usr/bin:/bin:…`, as
  under launchd. 8 tests:
  1. no rg on that PATH;
  2. a fresh agent dir: the fetch starts when the Permissions are made, before any command. The first home
     index ran *ripgrep* over the home (a logging wrapper installed by the fake fetch), and finds the key;
     fetched once;
  3. a failing fetch (offline): the walk finds the key, no rg ran, no second try in the process;
  4. a hanging fetch costs at most the wait; once it lands, `findRipgrep` names it;
  5. rg already in the agent dir: no fetch;
  6. no sandbox (permission control off): no fetch;
  7. an rg that never exits (holds the pipe): the paths it printed are kept at the timeout, and
     `--line-buffered` is in its args;
  8. `piRipgrepFetch` loads `ensureTool` from a package dir and calls it with `"rg"`; it returns nothing
     without one.
- `pi-runtime/policy/ripgrep-fetch.staged.test.mjs` (in `test:staged`):
  - the **stage's real Pi** has `dist/utils/tools-manager.js`;
  - `piRipgrepFetch` → `ensureTool("rg")` with `PI_OFFLINE=1` prints Pi's own "ripgrep not found. Offline mode
    enabled, skipping download." and fetches nothing. **1/1.**
- **Fail-before for item 2:** not run. The test imports the new exports.
- **Fail-before for line-buffering:** shown by the hand measurement above, not by a test. The test's wrapper
  cannot make real ripgrep block mid-walk.

### Seen live

The live instances ran under launchd, with no rg on PATH and a fresh agent dir each.

| When | Instance | What |
|---|---|---|
| 20:38:20 | `sat2` | `agent/bin/rg` (ripgrep 16.0.0) appears, fetched by the driver; **no index existed yet** |
| 20:39:20 | `sat2` | first home index written, **exactly 60 s later, `files: []`**: ripgrep stopped at the cap, matches lost in its buffer (the walk without ripgrep had kept 7 in round 1) |
| 20:52:13 | `sat2` | after `--line-buffered` (synced into the stage): the refresh keeps **20 files**, `~/.ssh/id_ed25519` and an App Store Connect `.p8` key included, still at the 60 s cap |
| 21:25:06 | `sat2c` (ProcessType Interactive, below) | `agent/bin/` created **5 s after the prompt** (fetch started with the Permissions) |
| 21:26:11 | `sat2c` | **first** index: ripgrep's, 20 files, the key and the `.p8` key included |
| 21:27:15–21:28:15 | `sat2c` | a rebuilt first index (old one moved aside to `target/sat2/`): its ripgrep ran **59.2 s**; the `date` the model ran printed 21:28:15, so the command waited for the index (`2-sat2c-bash-waits-for-index.png`) |

| **round 3** 00:42:57 | `sat3` (fresh, Interactive, permission control on) | `agent/bin/` created right after permission control was switched on and Pi was first asked for models. The fetched `rg` (ripgrep 16.0.0) is in it; its file times are the archive's (tar keeps them) |
| 00:43:14 | `sat3` | prompt in a fresh chat: "run exactly one bash command: `date -u +%T; ls`" |
| 00:43:24 | `sat3` | tccd (`target/sat3/tccd-first-index.log`): **`agent/bin/rg` (pid 62192)** asks for Desktop, Documents, Downloads, Media library and Full Disk Access, responsible process the dev engine. So ripgrep is listing the home |
| 00:44:23.8 | `sat3` | **first** home index written (`createdAt`), **21 files**, about 60 s after rg started: the cap again |
| 00:44:24 | `sat3` | the command's own output prints `00:44:24 README.md`: the bash ran **right after** the first index ("Worked for 1m 10s"). Screenshot: `scan-and-todo-2/3-sat3-bash-after-first-index.png` |

So the index uses ripgrep from the first build (**seen**, twice), the first sandboxed command runs once it is
written (**seen**), and folder listings **still hit the cap** (**seen**).

**Which host was seen.** Both live chats ran on the **Claude runtime's host** (`claude-driver/claude-host.ts`).
The one I called a "Pi" chat (`claude-bridge/claude-haiku-5-5`) runs there too, by design (`registry.rs`: a
`claude-bridge/*` pick runs on the native Claude runtime). The fresh instance has no other Pi provider.
So the **Pi extension host** (`extensions/cypher-permissions.ts`) passing `piRipgrepFetch()` was **not seen live**.
It is covered by `ripgrep-fetch.test.mjs` and the staged `cypher-permissions` suite.

### Why the cap is still hit: two causes, both measured

1. **launchd throttles the engine.**
   - A job without `ProcessType` gets "light resource limits … throttling its CPU usage and I/O bandwidth"
     (launchd.plist(5)). Its processes ran at priority 20, not 31. My dev plists and Cypher's own daemon
     plist (`apps/cypher/src/daemon.rs`) set none.
   - The same ripgrep listing of `~/.cypher/worktrees` (520k files, no privacy folders), as one-shot launchd
     jobs:

     | Job | Time |
     |---|---|
     | `Interactive` | **3 s** |
     | no `ProcessType` (warm cache) | **115 s** |
     | `Interactive` again | **2 s** |

   - The same throttling made fresh throttled instances fail "The Claude runtime driver did not start within
     120s" or "The Claude session did not start within 120s". That happened on sat2's first run and on all
     three sat2b runs. A `sample` of one such driver showed it inside V8 start-up, barely scheduled. By hand
     the same driver was ready in 5–16 s.
   - On `sat2c` (Interactive, priority 31) every run started at once.
   - Round 2 changed this in `daemon.rs`; that change is **not on this branch**. It is an owner decision (2b).
2. **Unanswered consent prompts.**
   - Once the walk is fast, it reaches the consent folders within a second. Every ripgrep thread then sits in
     `opendir` (a `sample`: all workers in `__open_nocancel` for the whole 3 s, no directory open).
   - tccd's log (`target/sat2/tccd-c.log`) for that rg (responsible: the dev `cypher` binary) shows **5
     requests never answered**: Photos, Documents, Media library, Downloads, Desktop. Its Full Disk Access
     and other Media library requests were answered within milliseconds.
   - They are prompts on the Mac's screen that nobody answers. The walk waits out its 60 s cap, and what it
     found is kept (20 files).
   - **Owner's decision (asked 21:40): keep scanning these folders; the cap stays for this branch.**

**A correction.** At 21:08 I told the owner the cap was "not a blocked folder" (option A of the first
question). That was wrong. Under throttling the walk never got to those folders within 60 s, and the
throttled sat2 engine's rg showed no pending request in the window I looked at. I asked again with the
corrected facts at 21:40; the answer was still A.

## 2b. The engine daemon runs unthrottled (`ProcessType Interactive`): OWNER DECISION, not on this branch

- **Status.** Round 2 wrote this change but did not commit it. The orchestrator then reviewed it and kept it off the
  branch: it changes the product's launchd daemon plist, which is outside this step's scope. Round 2 says the owner
  answered "A" to a question about it at ~21:40. That answer is **not** treated as approval of this diff. **Decide:**
  apply it as is, change it, or drop it.
- **Why it matters (measured in round 2).** The same ripgrep listing of `~/.cypher/worktrees` as a one-shot
  launchd job took:
  - **3 s** with `ProcessType Interactive`;
  - **115 s** with no `ProcessType` (warm cache);
  - **2 s** with `Interactive` again.

  Throttled dev instances also failed with "driver/session did not start within 120s" (section 2, cause 1).
  Cypher's daemon plist sets no `ProcessType` today, so the installed engine and everything it starts
  (Pi, the Claude driver, ripgrep) run under launchd's default background limits.
- **To apply:** `git apply docs/development/scan-and-todo-2/daemon-processtype.patch`. It checks clean on this
  branch's head.
- **What the patch does.** In `apps/cypher/src/daemon.rs` `render_launchd_plist` it adds
  `<key>ProcessType</key><string>Interactive</string>`, and `launchd_plist_shape` asserts it.
- **When it takes effect.** The plist is written by `cypher daemon install` and by setup
  (`install_for_setup`). An installed engine picks the key up the next time either one runs. I did not check
  whether an app update rewrites it.
- **Linux (systemd unit):** unchanged.
- **Live.** The key was checked only on hand-written dev plists (`sat2c`, and `sat3` in round 3), which is
  how dev instances start. A dev instance never goes through `daemon.rs`. Round 2's run of the patch's test
  (`cargo test -p cypher --bin cypher daemon`) was still compiling when the engine restart cut the session
  off, so it has **never been run**.

## 4. Round 2's hung staged run: the driver test left its driver running (round 3)

- **Symptom (round 2, 21:46 and 22:07).** `claude-driver/driver.staged.test.mjs` failed its first test,
  "ready … close exits 0", after 20 s (`no ready in 20 s`). The suite then never ended, and the driver
  (pid 87400) outlived the run.
- **Root cause of the hang and the orphan.** The test spawns `<stage>/bin/node claude-driver/main.mjs` and waits
  20 s for `ready`. On timeout the promise rejects, but nothing kills the child:
  - the driver lives on stdin, so it keeps running;
  - its pipes keep the test file's event loop alive, so that file (and the suite) never exits;
  - once the runner is gone, the driver is an orphan.

  `cypher-permissions.staged.test.mjs` already kills its Pi in a `finally`. The driver test did not.
- **Fix.** The test body runs in `try`/`finally`. If the driver is still alive at the end, it is `SIGKILL`ed
  and awaited. Any failure (no ready, wrong versions, bad exit) now ends the test cleanly.
- **Proof** (`target/sat3/orphan-probe.sh`). The probe used a stage clone whose `main.mjs` never prints ready
  and lives on stdin, as a stuck driver does:
  - old test: after 45 s the test runner was **still running** and the probe driver **alive**;
  - fixed test: the test fails at 20 s, the runner **exits at 21 s**, and **no driver** is left.
- **Why ready took >20 s in round 2: not proven.** In round 3 the same staged driver was ready in **1.2–1.5 s**
  (3 runs, `target/sat3/ready-time.mjs`), and the staged suites passed 28/28. Round 2's two failures overlapped
  its own cargo build of the engine (from 21:44). That points to load as the likely cause, but only the leak is
  fixed here. The 20 s timeout is unchanged.
- **Where it was seen to hang.** When round 3 checked, this session's process chain ran at priority 31, not
  throttled. What round 2's escalated commands ran under (the app's engine had restarted since) is unknown.

## Gates

All in round 3, on this branch's head (`target/sat3/*.log`), with CYPHER_/PI_ unset and Node 24.19.0.

| Gate | Result |
|---|---|
| pi-runtime `npm test` | **686 tests, 685 pass, 0 fail, 1 skip** (84 s). The skip is the pre-existing "isolated Runtime provider lifecycle" (needs `PI_PACKAGE_DIR`). Round 2 had the same: 674 before (673 + 1 skip); +1 driver, +3 deferred-globs, +8 ripgrep-fetch |
| Staged suites against the synced stage, outside the sandbox: `cypher-permissions.staged`, `policy-calls.staged`, `ripgrep-fetch.staged`, `claude-driver/driver.staged` (with the section-4 fix), `models.staged` | **28 tests, 28 pass, 0 fail, 0 skip** (106 s) |
| `scripts/check.sh fmt` (`cargo fmt --all --check`) | **clean** |
| `scripts/check.sh lint`, as CI's Lint (Linux): crate layers, compileall, `bash -n`, `node --check` on every `.mjs`, shellcheck, **headless clippy `--no-default-features` over the 14 headless crates, `--all-targets -D warnings`** | **pass** |
| `cargo test --locked -p cypher-engine --lib` | **546 passed, 0 failed, 2 ignored** |
| `scripts/check.sh macos-lint`: workspace clippy `--all-targets -D warnings`, then `cypher-ui` + `cypher` with `dev-capture` | **pass** (both clippy runs; only Rust's future-incompat notes for the dependencies `block` and `proc-macro-error2`) |
| `cargo test -p cypher --bin cypher daemon` (the daemon patch's test) | **not run**: the patch is not on the branch |

- **Round 3** cloned the stage (`target/sat3/stage`) and the build (`target/debug`) from round 2 with `cp -c`.
  `target/sat3/sync-stage.sh` copied 0 files: every staged `.ts` already equals this branch. The binary is round 2's
  clone of round 1's build of `1f553449`. No Rust has changed since `1f553449` (`git diff --stat 1f553449`:
  pi-runtime only). `sat3` started through the same no-op `cargo` shim, so it was not rebuilt.
- **The stage** is round 1's hand-built stage (`cypher-pi-runtime-1.5.2.7`, Pi 1.5.2), cloned with `cp -c`
  into `target/sat2/stage`. `target/sat2/sync-stage.sh` copied this branch's changed files over it: `driver.ts`,
  `claude-host.ts`, `cypher-permissions.ts`, `core.ts`, `discover.ts`. Every `policy/`, `claude-driver/`,
  `extensions/`, `tools/` and `features/` `.ts` in it was then compared equal to the branch.
  `scripts/package-pi-runtime.sh` was **not** run.
- **The dev binary** (`target/debug/cypher`, `rpc_probe`) is a `cp -c` clone of round 1's build of
  `1f553449`. It has the same Rust as this branch (no `daemon.rs` change; dev instances don't use that
  path anyway). Dev instances started through a no-op `cargo` shim on the plist's PATH (`target/sat2/shim/cargo`), so
  they were not rebuilt.
- **The shared build lock (round 2).** The Rust gates started at 21:43 after waiting about 50 min for
  `/tmp/cypher-wave1-heavy.lock` (held by csa2, then pc3c), then went ahead without it, as that brief allowed.
  Only `fmt` finished before the cut-off. In round 3 the lock did not exist, and no other cargo was running
  when the gates started (00:47).

## Where the brief was wrong

- **"Fetch Pi's ripgrep … so the index uses ripgrep from the start" as the fix for "listings block until the
  60 s cap".** ripgrep blocks on the same thing: every thread waits in `opendir` on unanswered consent prompts
  (Photos, Documents, Media library, Downloads, Desktop). Worse, with ripgrep the first index came back
  **empty** (block-buffered output lost at the cap), where the walk without ripgrep had kept 7 files.
  Fetching ripgrep alone made the launchd case worse until `--line-buffered`.
- **"Live check: folder listings don't hit the cap."** Not achievable while Desktop/Documents/Downloads are
  scanned and their prompts go unanswered. The owner kept that decision (A).
- **The premise that rg is faster than the walk under launchd.** Not the deciding factor. launchd's default
  resource limits made any walk ~40× slower (115 s vs 3 s). The engine daemon plist had the same default.
- **"The deferred `**` patterns in core.ts".** The bug is in the shared `listMatching`. A deferred glob is
  only affected when the part after its base does not start with `**`. No default pattern is deferred.
- **"If `docs/development/agy-round-4/08-bash-works-after-fix.png` is present".** It is not present in this
  worktree: the git status was clean, and `docs/development/agy-round-4/` does not exist here. Nothing to
  leave or exclude.
- **Round 1's report** said some listings still block for a launchd-run process ("not identified"). Now
  identified: throttling plus the five consent prompts.

Round 3's brief:

- **"Show: Pi bash runs after the first index."** The fresh instance has no Pi-only provider. Its only Pi models,
  `claude-bridge/*`, run on the Claude runtime by design. So the live check exercised the Claude host's copy of
  the policy, not the Pi extension host (section 2, "Which host was seen").
- **"ripgrep `**` anchoring fixed in `pi-runtime/policy/core.ts` deferred patterns."** The fix is in
  `policy/discover.ts` (`listMatching`, `rootedGlob`). `core.ts` only calls it, and is unchanged for item 3.
- **"Clone `pi-runtime/node_modules` if absent."** The round-2 worktree has none, and none is needed:
  `npm test` and the staged suites resolve packages from the stage.
- **"Run the instance with HOME inside this worktree if writing its data dir needs an approval."** Not needed. The
  launchd bootstrap, the stop and the bootout were approved by the reviewing model. The instance used the real
  HOME and its own `~/.cypher-development/local-*-sat3` dirs, as round 2's instances did.
- **The cause of round 2's stuck staged run.** It was a leak in the test itself (section 4), not something
  outside it.
- **`docs/development/agy-round-4/08-bash-works-after-fix.png`** is not present in this worktree either.

## Open questions

- **The cap** (owner: keep for this branch). Two follow-ups were offered:
  - (B) before the walk, open each consent folder in a child with a ≤2 s timeout and skip one that doesn't
    answer, until the next refresh;
  - (C) skip the consent folders in the home index.
  Until then, the first sandboxed command on a fresh agent dir waits up to 60 s while those prompts are
  unanswered.
- **Pending prompts on the Mac mini's screen.** My diagnosis raised consent prompts that nobody has answered:
  - for the dev `cypher` binary (`target/debug/cypher` of this worktree, identifier
    `cypher-b2225795a46f1ff0`): Photos, Documents, Media library, Downloads, Desktop;
  - for `rg` at `~/.cypher-development/local-engine-sat2/pi-runtime/agent/bin/rg`, from my one-shot probe
    jobs: Downloads, Documents, Media library, Photos, Desktop.

  Deny them, or leave them; they concern only dev binaries.
- **Two processes fetching at once.** Pi's `downloadTool` writes its archive to a fixed path in
  `<agentDir>/bin`. Two processes fetching at the same moment on a fresh agent dir could collide; the loser
  then gets no ripgrep for that process. This is Pi's code; not changed.
- **When the daemon plist is rewritten** on an installed app (only on install or setup?): not checked.
- **`ripgrep-fetch.test.mjs` skips its ripgrep cases** where no ripgrep exists (CI without Pi's managed rg),
  as `protected-home.test.mjs` does.
- **The daemon `ProcessType`** (2b): apply `daemon-processtype.patch` or not.
- **The Pi extension host live** (`extensions/cypher-permissions.ts` fetching ripgrep) was not seen live:
  this Mac's dev instances have no Pi-only provider.
- **Still open from round 1** (`scan-and-todo.md`):
  - An all-done plan reads "3/3 done". It could read e.g. "All 3 done" with one more table form
    (`{"when": {"remaining": 0}}`) and no code change.
  - Mapping the CLI's Task tools onto the live plan was not chosen. TodoWrite is used instead (item 1), and
    nothing maps the Task tools if the CLI ever offers them again.
- **Why round 2's staged driver took >20 s to be ready** is not proven (section 4). Load is the likely cause.

## Leftovers

- **Dev instances.**
  - `sat2` and `sat2b`: **stopped, booted out** (round 2).
  - `sat2c`: its engine (pid 31934, cwd in the round-2 worktree, checked with `lsof`) was **stopped** with the
    round-2 worktree's `dev-instance.sh stop all`, and the job **booted out** (round 3).
  - `sat3`: **stopped, booted out** (round 3). Afterwards no process of it was left (its two Claude drivers
    exited with the engine).
  - Their data stays in `~/.cypher-development/local-{engine,ui}-{sat2,sat2b,sat2c,sat3}`.
- **The round-2 worktree** (`cypher-scan-and-todo-2`) was not modified. It still has the uncommitted
  `daemon.rs` change and the draft of this report.
- **`target/sat3/`.** The stage (cloned from round 2's, synced, all equal), the hang-probe stage, the plist,
  scripts, logs and a tccd extract.
- **One-shot probe jobs** (`dev.cypher.sat2-probe`, `-rgtime`, `-rgtime2`, `-qos-*`): all booted out.
- **`target/sat2/`.** The stage (~680 MB clone), plists, scripts, logs, tccd extracts, samples, and both
  moved-aside sat2c index files.
- **The sat2 instance's chat 1** shows two "driver did not start within 120s" errors from the throttled first run.

## Commits (on `1f553449`)

| Commit | What |
|---|---|
| `ca0a14b8` | Claude driver: `CLAUDE_CODE_ENABLE_TASKS=false` + test |
| `ae720ef8` | rooted ripgrep globs for a `/` glob (deferred patterns) + regression test |
| `a216ac4d` | Pi's ripgrep fetched before the first index (both hosts) + tests + staged test |
| `c869010f` | ripgrep `--line-buffered` + test |
| (not committed) | engine daemon plist `ProcessType Interactive` + plist test: `scan-and-todo-2/daemon-processtype.patch`, owner decision |
| `185c899f` | round 3: `driver.staged` kills its driver when the test fails (section 4) |
| (this report) | report, four screenshots and the daemon patch in `docs/development/scan-and-todo-2/` |
