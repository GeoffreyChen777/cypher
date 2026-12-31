# Development

How the repository is laid out, the rules the code follows, and how to run the
same checks CI runs. [Architecture](../architecture.md) explains how the
product works; this guide is about working on it.

## Repository map

| Path | What it is |
| --- | --- |
| `Cargo.toml`, `rust-toolchain.toml`, `rustfmt.toml` | Rust workspace, pinned toolchain (with rustfmt and clippy), formatter settings |
| `.node-version`, `.xcode-version` | the Node and Xcode that CI and the scripts use |
| `crates/env` | `cypher-env`: every `CYPHER_*` environment variable, data directories, IPC socket paths |
| `crates/proto` | `cypher-proto`: wire types and the pure view derivations both frontends share |
| `crates/syntax` | `cypher-syntax`: tree-sitter syntax highlighting |
| `crates/doc` | `cypher-doc`: Loro session-doc and workspace-registry schemas, mirror layer, parts fold |
| `crates/update` | `cypher-update`: release checking and self-update for the engine, CLI and UI |
| `crates/net` | `cypher-net`: WebSocket dialing (happy eyeballs, proxies) and wake broadcasts |
| `crates/sync` | `cypher-sync`: Edge room clients (chat2, registry), presence, the SQLite docs store |
| `crates/harness` | `cypher-harness`: the `Harness` trait, Pi over its RPC protocol, the mock harness |
| `crates/rpc` | `cypher-rpc`: the typed RPC protocol, Unix IPC transport and device-room relay |
| `crates/engine` | `cypher-engine`: the engine — sessions, doc host, repos, terminals, auth, RPC service |
| `crates/ui` | `cypher-ui`: the gpui desktop app |
| `apps/cypher` | the `cypher` binary: headed app, `headless` engine and the CLI |
| `apps/edge` | the Cloudflare Worker and Durable Objects (TypeScript; [README](../../apps/edge/README.md)) |
| `apps/ios` | the SwiftUI iPhone client ([apps/ios/README.md](../../apps/ios/README.md)) |
| `apps/landing`, `apps/www-redirect` | the landing page and the www redirect Workers |
| `pi-runtime/` | the curated Pi runtime bundle: extensions, patches, release metadata ([README](../../pi-runtime/README.md)) |
| `packaging/` | packaging inputs: app icon, macOS `Info.plist` template and dmg art ([README](../../packaging/README.md)) |
| `protocol/` | the cross-language mirror inventory and shared test vectors ([README](../../protocol/README.md)) |
| `scripts/` | `dev-*` (local dev loop), `package-*` (release packaging), `check.sh` (all checks) |
| `scripts/ci/` | release tooling and CI helpers (`release.py`, actionlint, ShellCheck, crate layers, Xcode selection) |
| `scripts/tests/` | tests of the scripts and installer, cross-language vector runners, the doc link checker |
| `scripts/ops/` | Cloudflare usage and billing probes ([Cloudflare billing](../operations/cloudflare-billing.md)) |
| `docs/` | documentation, indexed in [docs/README.md](../README.md) |
| `.github/workflows/` | CI, deploy and release workflows ([CI/CD operations](../operations/ci-cd.md)) |
| `.github/actions/` | composite actions the workflows share (`setup-rust`) |
| `.agents/skills/` | runbooks for coding agents (the dev app procedure) |

## Crate layering

Each crate sits in one layer and depends only on crates in lower layers, in
`[dependencies]` and `[dev-dependencies]` alike. `scripts/ci/check-crate-layers.py`
holds the table and fails CI when a manifest breaks it; a new crate must be
added there.

| Layer | Crates |
| --- | --- |
| foundation | `cypher-env`, `cypher-proto`, `cypher-syntax` |
| model and transport | `cypher-doc`, `cypher-update`, `cypher-net` |
| clients | `cypher-sync`, `cypher-harness` |
| relay | `cypher-rpc` |
| engine | `cypher-engine` |
| desktop UI | `cypher-ui` |
| application | `cypher` |

Test-only use of a crate belongs in `[dev-dependencies]`.

## Checks

On multi-worktree Macs see [local build caches](build-cache.md) for the opt-in
pool manager, per-instance executable snapshots and safe reclamation.

`scripts/check.sh` is the one entry point; every CI step runs one of its
stages, so a stage that passes locally passes in CI.

```sh
bash scripts/check.sh fmt          # cargo fmt --check
bash scripts/check.sh lint         # scripts-lint, then rust-lint
bash scripts/check.sh scripts-lint # crate layers, Python byte-compile, bash -n,
                                   # sh -n, ShellCheck, node --check
bash scripts/check.sh rust-lint    # clippy -D warnings (headless crates)
bash scripts/check.sh rust         # rust-test, then rust-build
bash scripts/check.sh rust-test    # headless crate tests
bash scripts/check.sh rust-build   # development-profile suites, headless build, CLI tests
bash scripts/check.sh edge         # apps/edge typecheck, unit and workerd tests
bash scripts/check.sh scripts      # script/release/installer tests, doc links
bash scripts/check.sh runtime      # Pi runtime suites that need no staged runtime
bash scripts/check.sh workflows    # actionlint + workflow policy (downloads actionlint)
bash scripts/check.sh macos        # macOS: macos-lint, then macos-test
bash scripts/check.sh macos-lint   # workspace clippy -D warnings (gpui included)
bash scripts/check.sh macos-test   # icon and desktop UI (cypher-ui) tests
bash scripts/check.sh ios          # iOS (macOS): ios-lint, then ios-test (pinned Xcode)
bash scripts/check.sh ios-lint     # swift-format lint (strict) over apps/ios
bash scripts/check.sh ios-test     # simulator unit tests + offline launch (pinned Xcode)
bash scripts/check.sh all          # everything except ios; macos only on a Mac
bash scripts/check-linux.sh        # CI's Linux checks in Docker, from a Mac (below)
```

CI skips domain-scoped checks (Edge, Pi runtime, Linux Rust, macOS, iOS and the
Ubuntu 20.04 installer check) when a change cannot affect them;
`python3 scripts/ci/changed_areas.py --base origin/main` prints what it will run
([CI/CD operations](../operations/ci-cd.md#which-jobs-a-change-runs)).

`scripts-lint` (`lint`) and `workflows` download pinned ShellCheck and
actionlint binaries on first use. `CARGO=…`, `PYTHON=…` and `NODE=…` substitute
the tools, for example a wrapper that serializes heavy builds.

Tests per platform (why tests flaked, every flake since September and the rules
for fixing one: [flaky-tests.md](flaky-tests.md)):

- **Rust**: inline `#[cfg(test)] mod tests`, `foo/tests.rs` for larger suites,
  integration tests in `<crate>/tests/`. The engine's are one binary,
  `crates/engine/tests/it/`: a folder per area, fixtures in `support.rs`
  (`cargo test -p cypher-engine --test it bots::` runs one area). Some suites
  need a feature: `cypher-sync --features mock-server` (registry transport),
  `cypher-engine --features development` and `cypher --features development`.
  `cargo test --workspace` runs every default-feature suite on a Mac.
- **Edge**: `npm --prefix apps/edge test` runs the vitest unit tests beside each
  module (`src/**/*.test.ts`, including the golden route table in
  `src/index.test.ts`) and the workerd tests (`test/workerd/`) against real
  Durable Object SQLite; see [apps/edge/README.md](../../apps/edge/README.md).
- **Pi runtime**: `npm --prefix pi-runtime test` runs the `*.test.mjs` suites
  beside each module; the `*.staged.test.mjs` suites need a staged runtime and run
  inside `scripts/package-pi-runtime.sh` (see
  [pi-runtime/README.md](../../pi-runtime/README.md#tests)).
- **iOS**: `bash scripts/check.sh ios` (or `ios-lint` / `ios-test` separately), or Xcode; see
  [apps/ios/README.md](../../apps/ios/README.md).
- **Same tools as CI**: Rust (`rust-toolchain.toml`), Node (`.node-version`) and
  the iOS Xcode (`.xcode-version`, matched by build number) are pinned for both. CI
  fails when the runner lacks the pinned Xcode, so moving to a new Xcode is a
  deliberate one-line change. Desktop macOS builds run on `macos-26`, the macOS
  developers use, so releases link against the same SDK major.
- **Linux from a Mac**: `bash scripts/check-linux.sh` runs the `scripts`,
  `runtime` and `rust` stages in an `ubuntu:24.04` container with CI's Node,
  Python and Rust, and the Python 3.8 installer regressions in `ubuntu:20.04`
  (`scripts/ci/installer-py38.sh`, which CI runs too). It needs a running
  Docker engine (for example `colima start`); the first run builds the headless
  crates from scratch, later runs reuse the `cypher-linux-*` volumes.
- **Cross-language vectors**: `protocol/vectors/*.json` (registry merge core, chat2
  frames, device-room frames, preview codec and reducer) are loaded by the Rust,
  TypeScript and Swift tests; [protocol/README.md](../../protocol/README.md) lists every
  mirror, its tests and the vector schemas.
- **Scripts**: `scripts/tests/`; `test-linux-cli.py` also runs under Python 3.8 in
  an Ubuntu 20.04 container, so it and `apps/edge/src/install.sh` stay 3.8- and
  POSIX-sh-compatible.

## Running the app

- `scripts/dev-engine.sh [local|dev]` builds the `development` feature and runs a
  headless engine with the mock harness; `scripts/dev-app.sh [local|dev]` runs a
  UI attached to it over Unix IPC. Data lives in `~/.cypher-development/`;
  `CYPHER_DEV_INSTANCE=<name>` keeps a second checkout's instance separate.
  `scripts/dev-instance.sh start|status|capture NAME|stop [all]` runs both for
  one instance with pid files, logs and screenshots in its own data dirs (the
  `cypher-dev-app` skill in `.agents/skills/`).
  Typing `[mock:artifacts]` into a chat there answers with chat
  [artifacts](../features/artifacts.md), and `[mock:artifacts:revise]` with a
  revision of the page.
- `scripts/dev-demo.sh` starts an offline engine seeded with demo chats. `--work` seeds a
  run of thoughts between commands; `--permissions` seeds permission control: a settled
  deploy (commands outside the sandbox, blocked, denied, approvals filed under their
  calls), chats waiting on a permission card and on an ordinary question, and command
  rules in Settings → Permissions (the mock harness's `[mock:permissions]` and
  `[mock:permission-card]` markers); `--diffs` seeds an answer with chat-style and
  git-patch ```` ```diff ```` fences (the `[mock:diffs]` marker); `--artifacts` seeds a
  chat whose answer holds artifacts and whose second round revises one (the
  `[mock:artifacts]` and `[mock:artifacts:revise]` markers); `--changes` seeds four
  rounds on a small Git project (`scripts/demo/tasks-app`), each answer listing the files
  its round changed (the `[mock:changes:N]` markers); `--translation` seeds a Chinese
  request worked in English, each step between tool calls translating in the background
  while the next tools run, then the answer — one chat appending translations, one
  replacing them (the `[mock:translation]` and `[mock:translation:replace]` markers;
  paced, and every typed message plays the same run). A prompt containing
  `[mock:refs]` gets an answer citing this repository's files as inline code, to try
  the file-reference chips in a chat opened on a Cypher checkout.
- `scripts/demo/seed-workspace.py <engine-data-dir> <projects-dir>` seeds a running mock
  engine with two workspaces: plans in every state, routines, the sessions they run and
  a full Needs you page. The engine must have been started with
  `CYPHER_MOCK_RULES=<engine-data-dir>/mock-rules.json`: the script writes the mock's
  replies there as rules (`[{"match": [...], "script": [...]}]`, first match wins), so
  prompts it cannot write itself (a plan's brief, a routine's run, a result notice) get
  a fitting reply and no marker shows in a transcript. A prompt can also carry its own
  reply as `[mock:script]<json steps>[/mock:script]` (text, think, tool, ask, hold;
  `crates/harness/src/mock/script.rs`). The first workspace also gets connections
  to other people's workspaces with their questions and an open invite, written as rows
  (no Edge is behind them); `--connections` adds only those to an engine seeded earlier,
  and `CYPHER_DEV_NETWORK_PREVIEW=1` on the UI shows their controls while signed out.
- `scripts/dev-ios.sh` runs the iOS Dev bundle against a local Edge.
- `dev` mode syncs through a local Edge: [Local Edge development](local-edge.md).
- `scripts/e2e-smoke.sh` runs two headless engines against a local Edge.

The step-by-step rebuild-and-restart procedure (which processes to touch and how
to verify them) is in
[`.agents/skills/cypher-dev-app/SKILL.md`](../../.agents/skills/cypher-dev-app/SKILL.md).

## Conventions

### Rust

1. Module files: `foo.rs` + `foo/` for children; no `mod.rs` under `src/`
   (`tests/common/mod.rs` beside a crate's separate test binaries is exempt —
   cargo layout).
2. Tests: inline `#[cfg(test)] mod tests {}` up to ~150 lines; larger go to
   `foo/tests.rs` declared with `#[cfg(test)] mod tests;`. Integration tests in
   `<crate>/tests/`. A crate with more than a few of them keeps them in one
   binary, `tests/it/main.rs`, with a module per file and the shared fixtures
   in `tests/it/support.rs`: each separate file under `tests/` links the crate
   again, and cargo runs those binaries one after another.
3. Integration tests are hermetic and share their process. A test engine comes
   from `support::test_engine` (or a fixture built on it), which keeps its
   worktrees and its log with the test and starts nothing by the wall clock,
   and no test changes the process environment or working directory. Wait
   for a condition (`support::wait_for`, `waitUntil` in the iOS tests) rather
   than sleeping for a fixed time: a wait's budget only bounds a failure, so
   it is one long shared value, not a guess per call. A scripted harness
   ends its stream when its run is interrupted, as a real one does.
4. Imports: leaf/pure modules import explicitly; `use super::*` only in
   continuation files that extend the parent's type (`impl Shell` split files etc.).
5. Naming: child module rendering code is `render.rs` (not `rendering.rs`);
   settings pages are `<Topic>Page`; the epoch-milliseconds helper is `now_ms()`.
6. Visibility: inside private modules use bare `pub` for crate-visible items and
   `pub(super)` for parent-only; in library crates' public modules, `pub` is API —
   keep internals `pub(crate)` or private.
7. Errors: one thiserror enum per library crate; `anyhow` only in `apps/cypher`
   (`cypher-update` is a documented exception); no new `Result<_, String>` APIs in
   the engine.
8. Logging: `tracing` with structured fields (`error = %err`); no print macros in
   library crates; no explicit `target:`.
9. Env: every `CYPHER_*` read goes through `cypher_env` (`var` for a value, `var_raw`/`is_set`
   where an empty value must stay distinct from an unset one).
10. Locks: `std::sync::Mutex` for short critical sections, never held across
   `.await`; poisoning ignored through one `lock()` helper per crate.
11. Comments explain current behaviour and why; no dates, incident stories,
    review-round labels, or citations of files that don't exist.
12. RPC methods: a new method is one constant in `cypher_rpc::methods` plus one entry in
    `methods::SPECS` (forwardable, streaming, auth-handled, …); the engine derives its routing
    from that table and a test fails if a constant has no spec.
13. Futures stay small: a buffer or array held across `.await` goes on the heap (`vec!`),
    not inline. Inline it becomes part of the future, and in development builds every
    caller that awaits or boxes that future gets a stack slot of its full size; on a
    tokio worker the copies add up to its 2 MiB stack
    ([linux-it-sigsegv.md](linux-it-sigsegv.md)).

Lints live in `[workspace.lints]` in the root `Cargo.toml` (clippy settings in `clippy.toml`);
every package opts in with `[lints] workspace = true`, and CI runs clippy with `-D warnings`.
Library crates may not print (`print_stdout`/`print_stderr`); the `cypher` binary and the
example tools opt out at their crate roots, and tests are exempt. Crates without unsafe code
(`proto`, `doc`, `net`, `sync`, `update`, `syntax`) declare `#![forbid(unsafe_code)]`; every
remaining `unsafe` block carries a `// SAFETY:` comment. Prefer `#[expect(lint, reason = "…")]` for a new
local suppression.

### Swift (`apps/ios`)

- One primary type per file (`Type+Aspect.swift` for extension splits); the first
  line is a `//` purpose comment, and ports cite the desktop source file.
- Folders by feature (Home, Session, Workspace, Notifications, Auth, Composer,
  Transcript, Markdown) or layer (Sync, Models, Theme, Shared); dev rigs in
  `Development/`.
- Stores are `@MainActor @Observable final class`, transports are `actor`, members
  are `private` by default.
- Tests are named for behaviour, in folders mirroring the app's; helpers live only in
  `TestSupport` (repo fixtures through `TestSupport.repoRoot()`).
- Formatting is `swift-format` with `apps/ios/.swift-format` (lint runs in the `ios-lint` / `ios`
  check stages, with the Xcode pinned in `.xcode-version`); every configuration builds with complete Swift concurrency checking.

### TypeScript (`apps/edge`, `pi-runtime`)

- Kebab-case file names, ESM, 2-space indent, double quotes, semicolons,
  `import type` for types.
- Unit tests beside the module and named after it (`*.test.ts`; `*.test.mjs`
  in `pi-runtime`); workerd tests in `test/workerd/`, shared test helpers in
  `test/support/`.
- No raw control characters in source; comments describe current behaviour.
- The edge layout, handler chain and its extra rules (one Durable Object class
  per file, `Response | undefined` handlers, one identifier module, strict
  indexing) are in [apps/edge/README.md](../../apps/edge/README.md).

### Other files

`.editorconfig` records the indentation: 4 spaces for Rust, Swift and Python;
2 spaces for TypeScript, JavaScript, JSON, YAML, CSS, HTML and shell; LF line
endings and a final newline everywhere. Python scripts use only the standard
library, except `scripts/dmg-background.py`, which needs Pillow.

### Commits and branches

- Subject: imperative, sentence case, no trailing period, no `type(scope):`
  prefix, at most 72 characters. The body explains why when that is not obvious.
- Pure moves (`git mv` with only path-reference updates) go in their own commits so
  history follows renames; logic changes are separate commits.
- Release commits: `Release Cypher X.Y.Z` / `Release Cypher X.Y.Z for macOS`;
  runtime: `Runtime A.B.C.D: <summary>`.
- Tags: `cypher-linux-v*`, `cypher-macos-v*`, `cypher-ios-v*-b*`, `pi-runtime-v*`
  (checked by `scripts/ci/release.py`).
- Branches: `cypher/<topic>` for worktrees (the dev-instance tooling assumes it),
  otherwise `feat/*`, `refactor/*`; topic branches merge with a merge commit
  (`Merge branch '<name>'`).

## Before merging

- `bash scripts/check.sh all` passes (plus `ios` when iOS code changed).
- User-visible behaviour, wire formats, CLI flags, environment variables, settings
  files and release artifact names are unchanged, or the change says so.
- Docs that describe the changed code are updated, and links still resolve
  (`python3 scripts/tests/check-doc-links.py`).
- A cross-language contract (any row in [protocol/README.md](../../protocol/README.md))
  changed in every implementation and its shared vectors, in one commit.
- Release notes for user-visible changes go in `docs/releases/` with the release.
