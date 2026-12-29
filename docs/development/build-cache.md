# Local build pools

An optional policy for a Mac that builds several Cypher worktrees. It does not
change Cargo's global configuration, release builds, or hosted CI. Only use it
for checkouts you trust equally: Cargo artifacts can contain executable code.
Use one cache root per macOS user, not a shared network volume.

## Quick start

From the repository root as the logged-in user (no sudo):

```sh
scripts/cache.sh status
scripts/cache.sh install                 # opt in on this Mac, hourly LaunchAgent
scripts/build.sh cargo test --locked -p cypher-env --lib
scripts/build.sh test                    # headless tests
scripts/build.sh check macos-test        # any scripts/check.sh stage(s), default: all
scripts/build.sh ios                     # iOS unit tests + launch smoke
scripts/build.sh dev preview-one         # build a development snapshot, no launch
scripts/build.sh launch preview-two      # build + start one offline Interactive app
scripts/cache.sh gc --dry-run
scripts/cache.sh gc                      # apply the current policy, not a full clean
scripts/cache.sh uninstall                # disable the manager; keep data and caches
```

`CYPHER_BUILD_CACHE=1` opts in for a command without installing a service;
`CYPHER_BUILD_CACHE=0` opts out. Existing check, dev, E2E and simulator scripts
select the manager automatically on opted-in Macs. Explicit target/build or
DerivedData/package paths take precedence and are **unmanaged**. Raw `cargo`,
raw `xcodebuild`, older checkouts without these scripts and externally chosen
targets are not intercepted. Never pass a managed path as an override. For
one-off Rust commands use `scripts/build.sh cargo build|test|check|clippy …`.
Do not put release products, source, reports, test evidence or data in a pool.

## Layout and limits

Only the following directories below `~/Library/Caches/CypherBuild` are managed:

| Pool | Subdirectories | Default soft limit | Policy |
| --- | --- | ---: | --- |
| dev | `rust/dev` | 15 GiB | incremental; line tables; dev snapshots |
| verify | `rust/verify` | 20 GiB | no incremental or debuginfo; tests, builds, Clippy, E2E |
| ios | `ios/derived`, `ios/packages` | 8 GiB together | locked SwiftPM resolution; shared simulator products |

A pool is exclusive. Up to two builds can hold slots across pools. Each managed
Cargo invocation defaults to two compilation jobs. Same-pool callers queue
without occupying a second slot. The lease spans the command, tests and use
of the results, not just compilation. The immediate child inherits both lock
descriptors; an interrupted wrapper cannot drop that child's lease. The locks
are advisory. A raw tool writing directly to these paths is not protected.

The manager stores `config.json`, kernel lock files, directory registrations,
last usage/size and rotated `state/gc.log` under
`~/Library/Application Support/CypherBuild`. Values in `config.json` are
positive integers: `dev`, `verify`, `ios`, `low`, `critical`, `stop` are GiB;
`jobs` is one or two. Defaults are in `scripts/ci/build_cache.py`. No setting
accepts a cleanup path. Unrecognized or replaced pool directories are refused,
not adopted. Do not copy registrations between machines.

- Before building, check actual free space. Re-measure the completed pool on
  exit. The hourly collector uses recorded sizes and requests a fresh inventory
  daily. `status` and manual GC scan unlocked pools; busy sizes are estimates.
- When a pool exceeds its budget, reclaim incremental sessions first. When
  combined Rust usage exceeds 35 GiB, aim for 80% (28 GiB). If more is needed,
  evict idle trees, preferring obsolete toolchain pins and then least recently
  used pools. Drop iOS DerivedData before its package cache. Do not selectively
  remove fingerprints or individual dependency files.
- Below 40 GiB prefer pools unused for an hour. Below 20 GiB reclaim all
  available idle pools; refuse a new managed build if still below the threshold.
  Below 10 GiB report an emergency. Never kill running builds or reclaim their
  pools. These are admission checks and soft budgets, not a filesystem quota.
  Other processes and in-flight builds can temporarily exceed the targets.
- GC cannot recover space from legacy `target` directories, developer data,
  simulators or arbitrary temporary directories. Inventory and migrate those
  separately, after verifying ownership and inactivity.

## Running apps and operations

`scripts/build.sh launch NAME` uses a local embedded engine and a private
`~/.cypher-development/NAME` directory. The binary and `bin/build.json`
(checkout, revision, branch, dirty flag, features and timestamp) are published
under the dev lock. The LaunchAgent uses `ProcessType=Interactive` and a data
working directory, not the source tree. No permanent login item is installed
for a preview. Use a new name for each checkout. A loaded label is never
booted out automatically. Check it with `launchctl print gui/$(id -u)/app.letscypher.dev.NAME`.

For the mock/capture pair continue to use `scripts/dev-instance.sh` with a
unique `CYPHER_DEV_INSTANCE`. Both processes use the engine directory's
snapshot and retain separate data roots. Snapshot replacement is atomic;
restarting the UI does not replace the running engine process. Older instances
are not migrated automatically. Use `CYPHER_BUILD_CACHE=0` with their original
checkout and explicit paths if necessary.

The installer copies only the collector to the support directory, so hourly
GC survives removal of the installing worktree. Re-run `install` to upgrade.
It manages only `app.letscypher.build-cache`; it never installs a global Cargo
wrapper or alters unrelated LaunchAgents. Uninstall preserves settings as
`config.disabled.json` and does not delete build products or stop applications.
