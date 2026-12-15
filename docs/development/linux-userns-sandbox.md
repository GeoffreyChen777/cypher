# Linux hosts that restrict user namespaces: why permission control is off, and the scoped fix

Branch `cypher/linux-userns-sandbox` (from `origin/main` @ `08e71801`), commit only. 2026-12-14.

## Summary

- **Root cause.** Landstrip 0.20.0 (upstream commit `561a818`, 2026-10-20, "linux: Isolate sandboxed
  processes in user and PID namespaces") started running every Linux launch, `doctor`'s probe included,
  in new user, PID and mount namespaces and fails closed without them. Ubuntu 23.10+ sets
  `kernel.apparmor_restrict_unprivileged_userns=1`: an unconfined program that creates a user namespace is
  moved into AppArmor's `unprivileged_userns` profile, which has no capabilities there, so Landstrip's
  write of `/proc/self/setgroups` is refused. 0.18.38 (Runtime 1.5.2.7) used Landlock + seccomp only, no
  namespaces, which is why it worked on the same image.
- **Fix (chosen).** Ubuntu's documented mechanism: an AppArmor profile with the `userns` rule for the one
  binary, as Ubuntu ships for browsers in `/etc/apparmor.d`. The Runtime and the engine now say exactly
  why the sandbox is unavailable (a table of host facts, not an error string) and give **one** command
  that installs and loads such a profile for this install's Landstrip, with the Runtime version folder
  globbed so it survives Runtime updates. The restriction stays on for everything else.
- **Verified on GitHub's `ubuntu-24.04` and `ubuntu-24.04-arm` runners** with the restriction on: the
  detection and message, then the exact command the Runtime printed, then a working sandbox while
  `unshare -Ur` stays refused for other programs, a copy of Landstrip elsewhere stays refused, and a
  sandboxed command cannot create a user namespace of its own. The Pi Runtime release build ran
  green on both Linux runners with the scoped profile instead of the global sysctl.
- **A second bug found on the way.** Before this branch the user never saw the real reason at all:
  Landstrip 0.23 puts the failure text in `parameters.error`, which neither doctor parser read, so
  Settings and the chat said only "landstrip doctor failed". Both parsers are fixed and the runner's
  reply is now a verbatim case in `protocol/vectors/landstrip-doctor-v1.json`.
- Fail-open / fail-closed semantics are **unchanged**: without a sandbox, permission control is off with a
  warning, and Antigravity chats refuse to start.

## Root cause, with evidence

### What the runner says (run [49301365069](https://github.com/GeoffreyChen777/cypher/actions/runs/49301365069))

Both runners: Ubuntu 24.04.5, kernel `7.0.0-1018-aws` (x64) / `7.0.0-1020-azure` (arm64), AppArmor parser
4.0.1, `/etc/apparmor.d/abi/4.0` present. Host facts:

```
/proc/sys/kernel/apparmor_restrict_unprivileged_userns     1
/proc/sys/kernel/apparmor_restrict_unprivileged_unconfined 0
/proc/sys/user/max_user_namespaces                         55554
/proc/sys/kernel/unprivileged_userns_clone                 1
unshare -Ur true  ->  unshare: write failed /proc/self/uid_map: Operation not permitted
```

`landstrip doctor` (0.23.1, exit 1), verbatim, ending with a NUL byte:

```
{"parameters":{"available":{"filesystemTiers":[],"networkMediation":false,"processIsolation":false,"unixSocketFiltering":false},"backend":"container","error":"cannot set up sandbox: namespace probe: deny namespace setgroups: Permission denied (os error 13)","ok":false,"platform":"linux","supported":{...}}}
```

The kernel audit log for that doctor run (`dmesg`):

```
apparmor="AUDIT" operation="userns_create" class="namespace" info="Userns create - transitioning profile" profile="unconfined" comm="landstrip" requested="userns_create" target="unprivileged_userns" execpath="/home/runner/.cypher/pi-runtime/versions/1.10.0.3/npm/node_modules/@landstrip/landstrip-linux-x64/bin/landstrip"
apparmor="DENIED" operation="capable" class="cap" profile="unprivileged_userns" comm="landstrip" capability=21  capname="sys_admin"
```

So the namespace is created, but the process is moved into `unprivileged_userns`, whose capability
denials make the ID-map setup fail. The arm64 runner logs the same lines.

### What changed in Landstrip (upstream source, tags `0.18.38` … `0.24.2`)

- `0.18.38`: `src/platform/linux/{landlock,seccomp,filter}.rs`, no `CLONE_NEWUSER` anywhere.
- `561a818` (first in `0.20.0`): "Run sandboxed programs inside unshared user, PID, and mount namespaces …
  Fail closed if namespaces cannot be created."
- `0.23.1` `packages/landstrip/src/platform/linux/namespace.rs`: `clone(CLONE_NEWUSER | CLONE_NEWPID |
  CLONE_NEWNS | CLONE_NEWIPC)`, then `configure_id_maps` writes `"deny"` to `/proc/self/setgroups`
  (context "deny namespace setgroups", the error above), then `uid_map`/`gid_map`. `container.rs`
  `Sandbox::check_host` runs the Landlock probe, then `namespace::probe_with`; `doctor` reports that.
- Man page `landstrip(1)`, "Platform limits": "Both modes need user, PID, and mount namespaces." The other
  backend, `--backend machine` (KVM), also calls `namespace::probe()` (`machine.rs:92-94`) and needs
  `/dev/kvm`, so it is no way out.
- `0.24.2` is unchanged here (same `setgroups` write, same man page line); no release mentions AppArmor.

## Options considered

| Option | Verdict |
|---|---|
| Global `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` (the CI workaround and the 0.4.13 notes) | Rejected for users: turns Ubuntu's protection off for every program. CI no longer uses it. |
| **Scoped AppArmor profile with `userns,` for this install's Landstrip** (Ubuntu's documented way, like `/etc/apparmor.d/chrome`) | **Chosen.** Verified on both runners; the restriction stays on for every other path. |
| Landstrip `--backend machine` | No: needs user namespaces as well, plus `/dev/kvm`. |
| Landstrip configuration or a documented helper/setuid path | None exists in 0.23.1 or 0.24.2 (source, man page, README). |
| Patch Landstrip to skip namespaces | Not allowed: `pi-runtime/patches` patches Pi packages only, never Landstrip, and it would weaken the sandbox. |
| Go back to Landstrip 0.18.38 | Loses 0.20+'s process isolation and every later fix; not this task's call. |
| A root-owned copy of the binary (e.g. `/usr/local/libexec/cypher/landstrip`) with an exact-path profile | Tighter scope (see below), but must be redone at every Landstrip update and needs the Runtime to prefer that copy. Owner question. |

### The command

For the default install on x64 the Runtime and the engine produce (one line, needs sudo once):

```sh
printf '%s\n' 'abi <abi/4.0>,' 'include <tunables/global>' 'profile cypher-landstrip-<fnv> "/home/<user>/.cypher/pi-runtime/versions/*/npm/node_modules/@landstrip/landstrip-linux-x64/bin/landstrip" flags=(unconfined) {' '  userns,' '}' | sudo tee /etc/apparmor.d/cypher-landstrip-<fnv> >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/cypher-landstrip-<fnv>
```

- **Which path.** On Linux the Runtime is unpacked at `<data dir>/pi-runtime/versions/<version>/`
  (`crates/engine/src/pi/runtime.rs` `install_inner`), with `<data dir>/pi-runtime/current` a link to it;
  the data dir is `~/.cypher` unless `CYPHER_DATA_DIR` says otherwise. Landstrip's `binaryPath()` returns
  the real path, and AppArmor attaches by the real path at exec, so the attachment is built from the
  binary's **real** path (the engine canonicalizes `current/…`) with the segment after
  `pi-runtime/versions/` replaced by `*`. Other data dirs (dev instances) get their own profile: the
  name is `cypher-landstrip-` plus the attachment's FNV-1a 32-bit hash. A path with characters a quoted
  AppArmor rule or a single-quoted shell word can't hold safely (`"`, `'`, `\`, glob characters, `.`/`..`
  components, control characters) gets no command, only the reason.
- **What the glob costs in scope.** The profile lets *any* executable at a matching path use user
  namespaces. Those folders belong to the user, so a program running as that user could place a binary
  there and bypass the restriction for itself. The restriction remains for every other path, and for
  other users (the attachment names this home). The profile is `flags=(unconfined)` with only `userns`
  added: Landstrip ran unconfined before, so no other confinement is lost. Commands inside the sandbox
  inherit the profile (`/proc/self/attr/current` read `cypher-landstrip-probe (unconfined)` inside it), but
  Landstrip's own filter refuses them a new user namespace (`unshare: unshare failed: Operation not
  permitted`, verified). Ubuntu's shipped profiles name root-owned paths, so this is weaker than those;
  the root-owned-copy option above would match them.
- **Persistence and removal.** Profiles in `/etc/apparmor.d` are loaded at boot by `apparmor.service`
  (Ubuntu's mechanism; not rebooted on a runner, so inferred). Removal, verified on the runner:
  `sudo apparmor_parser -R /etc/apparmor.d/<name> && sudo rm /etc/apparmor.d/<name>`; doctor fails again.

## Product behaviour

The reason comes from a table, first match wins, Linux only (`pi-runtime/policy/sandbox-host.ts`,
`crates/engine/src/pi/sandbox_host.rs`):

| reason | doctor failed in | host fact | command |
|---|---|---|---|
| `userns-apparmor` | the namespace stage (`namespace`/`setgroups`/`uid_map`/`gid_map`) | `apparmor_restrict_unprivileged_userns` = 1 | the scoped profile |
| `userns-disabled` | namespace stage | `max_user_namespaces` = 0, or `unprivileged_userns_clone` = 0 | no scoped one; since `cypher/ui-leftovers` the system-wide sysctl as `systemCommand`, labelled as system-wide (see `docs/development/ui-leftovers.md`) |
| `userns-blocked` | namespace stage | none of the above (e.g. a container) | none |
| `landlock` | the Landlock probe | — | none (kernel too old) |
| `other` | anything else, every other platform | — | none |

- **In a chat** (the once-per-chat notice and `/perm`): "Permission control is unavailable on this device:
  <Landstrip's error>. Commands and file tools run without restrictions." then the reason, the lead line,
  the command on its own line, and "After it has run, use Check again in Settings → Permissions; chats
  started from then on are sandboxed." The runner's real output of this text is in the CI log (below).
- **Antigravity**: the refusal now says the reason and "Settings → Permissions shows the one command that
  fixes it" instead of "Turn it on in Settings → Permissions" (which was wrong on such a host).
- **Settings → Permissions (desktop)**: the card's detail is the reason; under it, when a scoped fix
  exists, the lead line, the command in a mono box, **Copy command** and **Check again** (asks the engine
  again, which re-runs `landstrip doctor`), and a note that chats started afterwards are sandboxed.
  Without a command, only Check again.
- **iOS** mirrors it: `PermissionSnapshot.Status.problem` decodes the engine's field; the status footer
  says the reason; a section shows the command (selectable), Copy command and Check again (reloads from
  the engine). Same words as the desktop, from the vector's `display`.
- A running chat keeps the status it started with (the Runtime checks once per process, and a chat's
  enforcement does not switch on mid-session); new chats pick the fix up. This is the existing behaviour,
  now said in the text.

## What changed (commits)

- `8bb5b67e` Runtime: `pi-runtime/policy/sandbox-host.ts` (table, host facts, attachment, profile name,
  command), `pi-runtime/policy/sandbox.ts` (`doctor` exported, failures carry `problem`,
  `parseDoctorReport` reads `parameters.error`), `pi-runtime/policy/core.ts` (`unavailableLines` in the notice
  and `/perm`), `pi-runtime/agy-driver/driver.ts` (`unenforced`), tests
  `pi-runtime/policy/sandbox-host.test.mjs` (added to `npm test`) and `pi-runtime/agy-driver/driver.test.mjs`;
  vectors `protocol/vectors/sandbox-host-v1.json` (new) and `protocol/vectors/landstrip-doctor-v1.json`
  (two cases).
- `e2690b1c` Engine and desktop: `crates/engine/src/pi/sandbox_host.rs` (twin of the table, vector
  tests), `crates/engine/src/pi/permissions.rs` (`PiPermissionStatus.problem`, real path, parser fix),
  `crates/engine/src/rpc/antigravity.rs` (test fixture), `crates/ui/src/settings/permissions.rs` (card,
  Copy command, Check again, vector test).
- `521f9cdf` CI: `.github/workflows/ci.yml` `runtime-sandbox-linux` (matrix x64 + arm, no sysctl; detect →
  run the Runtime's command → re-check), `pi-runtime/policy/sandbox-host.linux.test.mjs`,
  `.github/workflows/release-pi-runtime.yml` (scoped profile for the staged Landstrip instead of the
  sysctl; `CYPHER_REQUIRE_SANDBOX=1` on Linux), `scripts/ci/landstrip-apparmor.mjs`,
  `pi-runtime/extensions/cypher-permissions.staged.test.mjs` (fails instead of skipping when a sandbox is
  required).
- `b44bc21f` ci.yml: a blank comment line between the job's old and new comment paragraphs.
- `0279c1f9` and the commit after it: this report.
- `2bae81c5` iOS: `apps/ios/Cypher/Models/PermissionSettings.swift`,
  `apps/ios/Cypher/Permissions/PermissionSettingsView.swift`,
  `apps/ios/CypherTests/Composer/PermissionSandboxProblemTests.swift`.

The CI job's name changed from "Runtime sandbox (Linux)" to "Runtime sandbox (ubuntu-24.04)" and
"Runtime sandbox (ubuntu-24.04-arm)"; `main` has no branch protection or required checks (checked with
`gh api`), so nothing depends on the old name.

## Tests and results

Local (macOS, Mac mini):

| Gate | Result |
|---|---|
| `npm --prefix pi-runtime test` | 860 tests, 860 pass, 0 fail |
| `pi-runtime/policy/sandbox-host.linux.test.mjs` on macOS | 2 skipped (Linux CI only, by design) |
| `cargo test -p cypher-engine --lib` | 575 passed, 0 failed, 2 ignored |
| `cargo test -p cypher-ui --lib` | 1405 passed, 0 failed, 1 ignored |
| `cargo clippy --locked -p cypher-engine -p cypher-ui --all-targets -- -D warnings` | clean |
| `cargo fmt` (engine, ui) | clean |
| iOS `CypherTests` (own simulator, `scripts/ci/ios-unit-tests.sh`) | 961 tests, 0 failures, 7 skipped; the 3 new tests pass |
| `xcrun swift-format lint --strict` on the touched Swift files | clean |
| actionlint 1.7.12 (the CI pin) on all workflows; `scripts/ci/workflow_policy.py`; `node --check` on new `.mjs`; `scripts/ci` unit tests | clean |

Not run locally: the headless `--no-default-features` clippy of the lint stage and the headless
`rust-test` stage (the disk had about 1 GB left after the iOS build). They ran on the probe branch
instead: the lint stage is green; `rust-test` hits a pre-existing intermittent SIGSEGV in the engine's
`it` suite, which main has too (below). Every other headless suite in that stage passed on the runner
(engine lib 575 passed / 2 ignored, and the smaller crates' suites).

## Verified on GitHub's runners vs only inferred

Probe branch `cypher/linux-userns-probe` (throwaway; workflows added there only, never on this branch):

| Run | What it showed |
|---|---|
| [49301365069](https://github.com/GeoffreyChen777/cypher/actions/runs/49301365069) (raw probe, x64 + arm) | Host facts and doctor failure above; scoped profile loads (`apparmor_parser -r` exit 0, listed by `aa-status`); doctor `ok:true` after it with the sysctl still 1; `unshare -Ur` still refused; a sandboxed `touch $HOME/denied` denied, `/tmp` write allowed, nested `unshare -Ur` refused inside; another version folder matches the glob; a copy under `$RUNNER_TEMP` still fails; unloading the profile brings the failure back. |
| [49304508390](https://github.com/GeoffreyChen777/cypher/actions/runs/49304508390) (ci.yml's `runtime-sandbox-linux` job, copied verbatim; x64 + arm) | Restriction on: `sandbox-host.linux.test.mjs` passes (reason `userns-apparmor`, the doctor text reaches the status, the command names the globbed attachment, the chat text has reason/lead/command/re-check; printed in the log). The job runs the exact command the test got from the Runtime. Then: doctor available, sysctl still 1, `unshare -Ur` refused, a copy elsewhere refused, nested userns refused inside the sandbox; `nested-roots.sandbox.test.mjs` 2/2 with `CYPHER_REQUIRE_SANDBOX=1`. |
| [49304516315](https://github.com/GeoffreyChen777/cypher/actions/runs/49304516315) (`release-pi-runtime.yml`, `workflow_dispatch` = build-only) | Success on all jobs. Both Linux builds loaded the scoped profile for the staged Landstrip (`…/target/package/cypher-pi-runtime-1.10.0.3-linux-x86_64/…` and `…-linux-aarch64/…`), no sysctl; "the staged Landstrip sandboxes where CYPHER_REQUIRE_SANDBOX=1" passed; every staged suite reported 0 failures. |
| [49307011399](https://github.com/GeoffreyChen777/cypher/actions/runs/49307011399) (ci.yml's `scripts`, `runtime-sandbox-linux`, `lint-linux`, `test-linux`, copied verbatim) | `Lint (Linux)` green: `cargo fmt --check`, the headless `--no-default-features` clippy with `-D warnings`, shellcheck, `compileall`, `node --check`. Both sandbox jobs green again. `Scripts and workflows` failed only on the probe file's own name (`workflow_policy.py` wants `ci*.yml`). `Test (Linux)` failed twice (the run and a re-run) with the engine `it` binary killed by SIGSEGV; see "A pre-existing crash" below. |
| [49307922256](https://github.com/GeoffreyChen777/cypher/actions/runs/49307922256) (ci.yml's `scripts` job, probe file renamed) | Green: workflow lint, scripts and release tooling tests, the installer on Python 3.8, the docs-link check and the Runtime suites on Linux. (The run before it, 49307482559, failed only the docs-link check because this report was not committed yet.) |
| [49309453752](https://github.com/GeoffreyChen777/cypher/actions/runs/49309453752), [49311409834](https://github.com/GeoffreyChen777/cypher/actions/runs/49311409834), [49313975843](https://github.com/GeoffreyChen777/cypher/actions/runs/49313975843) | The engine `it` suite, this branch against unmodified main `08e71801`; see "A pre-existing crash" below. |

### A pre-existing crash in the engine's `it` suite on Linux (not caused by this branch)

While verifying, `Test (Linux)` (`scripts/check.sh rust-test`) died twice on this branch with
`process didn't exit successfully: target/debug/deps/it-0f52c283dd4aba4b (signal: 11, SIGSEGV)`. It is
intermittent and **main has it too**: the `it` suite built from unmodified main `08e71801` crashed the same
way on the same runner image.

| Ref | Rounds of the whole `it` suite | SIGSEGV | an assertion failure | clean |
|---|---|---|---|---|
| this branch | 15 (2 + 1 in CI's job, 12 under gdb in 3 shards) + 1 single-threaded | 4 | 4 | 8 |
| main `08e71801` | 14 (1 plain, 12 under gdb in 3 shards, 1 more under gdb before a backtrace run's script stopped) | 2 | 1 | 11 |

Under gdb the fault is the same on both refs: a `tokio-rt-worker` thread stops with SIGSEGV at
`__GI___libc_read (… fd=1081)` (main) / `(… fd=1088)` (branch), while tests such as `e2e::conversion::*`,
`repos::repos_di…` and `repos::git_ref_…` are running. The faulting thread's backtrace on main (run
49313975843, shard 4, round 1):

```
#0  __GI___libc_read (fd=1075, buf=0x7fffac01aaa5, nbytes=59) at ../sysdeps/unix/sysv/linux/read.c:26
#2  <std::process::ChildStderr as std::io::Read>::read ()
#3  <tokio::process::imp::ChildStdio as tokio::io::async_read::AsyncRead>::poll_read ()
#10 <tokio::process::Child>::wait_with_output::{closure#0} ()
#12 <cypher_engine::git::repos::Repos>::git::{closure#0} ()
#13 <cypher_engine::git::repos::Repos>::current_branch::{closure#0} ()
#14 cypher_engine::git::diff_sync::capture_diff_against::{closure#0} ()
#17 cypher_engine::rpc::diffs::get_checkout_file_diff_text::{closure#0} ()
…  cypher_rpc::server::handle_request, tokio multi-thread worker
   0x7ffff7d1b9a8 <__GI___libc_read+72>:  syscall
=> 0x7ffff7d1b9aa <__GI___libc_read+74>:  cmp    $0xfffffffffffff000,%rax
```

The stop is on the instruction right **after** the `read` syscall, which touches no memory, so this is
not an ordinary bad access by this code. That fits the kernel forcing SIGSEGV when it cannot write the
frame for a signal it is delivering to this thread on the way out of the syscall (for example SIGCHLD from
the `git` child that just exited, on an alternate signal stack too small for the CPU's saved state), or a
SIGSEGV sent from outside; nothing in the repository sends SIGSEGV. This is a hypothesis, not verified.
This branch touches none of that path (git diff capture, tokio process I/O); 4 of 16 against 2 of 14
is too small a sample to say whether the rates differ.

Main's recent CI runs show only ordinary assertion flakes in `Test (Linux)` (for example
`bots::network::an_engine_start_pulls_every_room`, `turns::e2e::wrong_id_respond_is_rejected_and_correct_answer_still_resumes`),
so the crash is rare there too; it is not hidden here, and it is out of this task's scope: it is listed
as an open item for its own root-cause fix.

Only inferred, not verified:

- The desktop and iOS Settings card **on screen**: there is no Linux desktop here and macOS always
  sandboxes, so the unavailable state with a command was never seen rendered; it is covered by unit tests
  only (the text and the vector), not by a screenshot.
- The engine's `status()` against a real failing doctor on Linux: covered by the vector and the parser
  case, and by the Runtime twin which did run on the runners; the engine itself never ran on a runner
  against the restricted host.
- Desktop Ubuntu releases other than the 24.04 runner image (23.10, 24.10, 25.x), persistence across a
  reboot, and hosts with `userns-disabled` / `userns-blocked` / `landlock` (table cases, unit-tested only).

## Cleanup

The remote branch `cypher/linux-userns-probe` was deleted when the work was done (`git push origin --delete
cypher/linux-userns-probe`); its probe commits only ever existed there (built with a separate index and
`git commit-tree`, never on this branch). The workflow runs stay in the Actions history.

No draft PR was opened. The iOS simulator "Cypher userns sandbox" (`48ACDAF7-EA24-4D9B-AB76-2B0F57C60E02`)
was deleted after the iOS tests, and this worktree's build output (`target/`, cloned from a sibling
worktree) and helper files were removed to give the disk back.

## What the brief got wrong or left out

- "Release notes tell Linux users the sysctl workaround": true, but before this branch the user could not
  even see why: with Landstrip 0.23 the failure text sits in `parameters.error`, which neither parser
  read, so the status said "landstrip doctor failed" (reproduced by the new unit test with the runner's
  verbatim reply before the parser fix). The brief's quoted error string came from CI logs of
  `landstrip doctor` itself, not from what Cypher showed.
- The change is not "between 0.18.38 and 0.23": it landed in 0.20.0 (`561a818`).
- No Landstrip backend, option or helper avoids user namespaces (the brief listed these as possibilities);
  0.24.2 is the same.

## Owner questions

1. **Release.** This needs a Runtime release above 1.10.0.3, i.e. **Runtime 1.10.0.4** (the chat text, the
   Antigravity refusal, the doctor parser), a desktop release (the engine's `problem`, the parser fix and
   the Settings card; the next desktop version after 0.4.13), and an iOS build for the phone's section.
   Each side works alone: an older desktop with Runtime 1.10.0.4 shows the command in chats only; a new
   desktop with an older Runtime shows it in Settings (the engine runs doctor itself); older iOS ignores
   the new field. So **the minimum Cypher version does not need to rise**. `pi-runtime/release.json` was
   not bumped here.
2. **Should Cypher offer to install the profile itself** (a button that runs the command through
   `pkexec`)? My recommendation: not now. The copyable command is transparent, works over SSH and on
   headless servers (no polkit agent there), and the user sees exactly what gets root. A pkexec button
   could come later for desktop sessions.
3. **Scope of the profile:** ship the per-user glob now (survives Runtime updates, user-writable path, see
   "What the glob costs"), or move to a root-owned copy of Landstrip with an exact-path profile (as tight as
   Ubuntu's own profiles, but the command must be re-run whenever Landstrip changes and the Runtime must
   prefer that copy)? Recommendation: the glob now; the root-owned copy only if the owner wants Ubuntu's
   standard of scope.
4. **The 0.4.13 release notes** tell Linux users to run the global sysctl; the next notes should replace
   that with "Settings → Permissions shows the one command" (not edited here: 0.4.13 is released).
5. `userns-disabled` (Debian's switch or `max_user_namespaces=0`) gets no command by design, because only a
   system-wide switch exists; should it show the sysctl line anyway, labelled as system-wide? (Owner default:
   yes. Done on `cypher/ui-leftovers` as `systemCommand`; see `docs/development/ui-leftovers.md`.)
6. **The engine `it` SIGSEGV on Linux** (above) is pre-existing on main and needs its own root-cause fix;
   until then `Test (Linux)` can fail on any PR that touches Rust. Should it be the next task?
7. Not done, small: Settings → Providers → Antigravity's "can't start on this device" line (desktop
   `control_line` and the phone's `antigravityControlNote`) could point to Settings → Permissions too.
