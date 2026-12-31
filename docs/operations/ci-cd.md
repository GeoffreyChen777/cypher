# CI and release operations

## Workflows

| File | Name | Runs on | What it does |
| --- | --- | --- | --- |
| `ci.yml` | CI | pull requests, pushes to `main`, manual | every check below; no deployment credentials |
| `deploy.yml` | Deploy | pushes to `main`, main-only manual | tests one fresh `main` snapshot and deploys the three Workers from it |
| `release-linux.yml` | Release (Linux) | `cypher-linux-v<version>-b<build>` tags, manual | builds and publishes the Linux channel **alone** |
| `release-macos.yml` | Release (macOS) | `cypher-macos-v<version>-b<build>` tags, manual | builds and publishes the macOS channel **alone** |
| `release-ios.yml` | Release (iOS) | `cypher-ios-v<version>-b<build>` tags, manual | builds, verifies and uploads to TestFlight |
| `release-pi-runtime.yml` | Release (Pi Runtime) | `pi-runtime-v<version>` tags, manual | publishes the Runtime channel **alone** (see below) |

A manual run of a release workflow is **always build/validate-only**, even when
a tag is selected. A desktop tag's version must match
`[workspace.package].version` in `Cargo.toml`; an iOS tag must match
`MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in the Xcode project; a
Runtime tag must match `pi-runtime/release.json`.

`deploy.yml` deliberately does not use per-push path deltas: skipped/pending
pushes and `grep -q`/SIGPIPE must not omit changes.

### CI jobs

Each step of `ci.yml` runs one stage of `scripts/check.sh` (see
[Development](../development/README.md#checks)), so a stage that passes locally
passes in CI.

| Job | Runner | Runs | Stages |
| --- | --- | --- | --- |
| Changed areas | `ubuntu-24.04` | always | decides the six optional areas and two vector stages below |
| Repo checks | `ubuntu-24.04` | always | `workflows`, `scripts-lint` (crate layers, Python byte-compile, `bash -n`, `sh -n`, `node --check`, ShellCheck), `scripts` (source policy, CI/release/CLI/doc-link tests), plus conditional `edge`, `runtime` and Python 3.8 Ubuntu 20.04 installer regressions (`installer`) |
| Runtime sandbox (`ubuntu-24.04`, `ubuntu-24.04-arm`) | `ubuntu-24.04`, `ubuntu-24.04-arm` | Runtime | Linux Landstrip + AppArmor userns sandbox verification |
| Lint and test (Linux) | `ubuntu-24.04` | Rust or Rust vectors | `fmt`, `rust-lint` (clippy `-D warnings` over the headless crates), `rust-test` (every headless crate's tests), `rust-build` (development-profile suites, the headless build and its CLI tests), or `rust-vectors` alone (Swift-only wire changes) |
| Lint and test (macOS) | `macos-26` | macOS or Swift vectors | `fmt`, `macos-lint` (clippy `-D warnings` over the whole workspace), `macos-test` (icon and `cypher-ui` suite) and conditional `macos-vectors` (standalone Swift wire vectors) |
| Lint and test (iOS) | `xcode-27` | iOS | `ios-lint` (`swift-format` lint, run before restoring SwiftPM cache) and `ios-test` (`CypherTests` and offline launch on a simulator, with the Xcode the archive job uses) |

`Repo checks` always runs workflow policy, script linting and the
repository-wide source policy, and runs `edge`, `runtime` and the Python 3.8
Ubuntu 20.04 installer regressions conditionally on the same runner. Every
other job (`Runtime sandbox`, `Lint and test (Linux)`, `Lint and test (macOS)`
and `Lint and test (iOS)`) depends only on `Changed areas`, with no Linux
pre-gate ahead of macOS, so `Lint and test (macOS)` and `Lint and test (iOS)`
enter their runner queues immediately as soon as `Changed areas` finishes. The
three platform jobs share one symmetric structure (`lint` then `build/test`):
all headless Linux Rust stages share one `Lint and test (Linux)` job, all
desktop macOS stages share one `Lint and test (macOS)` job, and `Lint and test
(iOS)` runs `ios-lint` to fail fast before restoring the SwiftPM cache and
running `ios-test`. Consolidating Linux and macOS keeps CI to 2 Cargo caches
(1 Linux + 1 macOS instead of 5) and cuts macOS runner contention in half. Pure
macOS UI/packaging changes (`rust=false`, `macos=true`) skip `Lint and test
(Linux)` completely and still enforce `cargo fmt` inside `Lint and test
(macOS)`.

### Which jobs a change runs

`scripts/ci/changed_areas.py` reads the changed files and switches six optional
areas (plus two cross-language vector stages) on or off; a skipped job shows as
skipped, not as passed.

- **Rust** (`Lint and test (Linux)`) is skipped only when **every** changed
  file is known not to reach a headless Rust build or test: `docs/`, the
  top-level documentation and editor files (`AGENTS.md`, `LICENSE`,
  `README.md`, `THIRD_PARTY_NOTICES.md`, `.editorconfig`), `.agents/`,
  `.github/` (other than `ci.yml` and `.github/actions/`), `apps/ios/`,
  `apps/edge/`, `apps/landing/`, `apps/www-redirect/`, `pi-runtime/`,
  `prototypes/`, `scripts/ops/`, standalone `scripts/tests/*-vectors.swift`
  runners (which still trigger `macos-vectors` without compiling Rust), and the
  macOS-only paths below (`MACOS_ONLY`: `crates/ui/`, `packaging/`,
  `scripts/macos-icon.swift`, `scripts/package-macos.sh` and
  `scripts/tests/test-macos-icon.sh`). The exceptions are the files headless
  Rust does embed or read in tests (`RUST_READS`): `apps/edge/src/install.sh`,
  `pi-runtime/agents/*`, `pi-runtime/claude-driver/models.json`,
  `pi-runtime/model-service.mjs`, `pi-runtime/policy/config.ts` and
  `pi-runtime/provider-service.mjs`. A path the script does not list runs both
  `rust` and `macos`.
- **macOS** (`Lint and test (macOS)`) runs whenever `rust` is true or any
  changed file matches `MACOS_ONLY`; pure `MACOS_ONLY` changes skip `Lint and
  test (Linux)` completely and still run `fmt` inside `Lint and test (macOS)`.
- **iOS** (`Lint and test (iOS)`) runs when the change touches what the app and
  its tests are built from: `apps/ios/`, `protocol/`, `.xcode-version` and the
  iOS scripts.
- **Edge** (the Edge steps in `Repo checks`) runs when the change touches
  `apps/edge/`, `protocol/`, `.node-version` or `scripts/check.sh`.
- **Runtime** (the Pi runtime step in `Repo checks` and `Runtime sandbox`) runs
  when the change touches `pi-runtime/`, `crates/harness/src/pi/`, `protocol/`,
  `scripts/package-pi-runtime.sh`, `.node-version` or `scripts/check.sh`.
- **Installer** (the Python 3.8 Ubuntu 20.04 regression step in `Repo checks`)
  runs when the change touches `apps/edge/src/install.sh`,
  `scripts/tests/test-linux-cli.py`, `scripts/ci/installer-py38.sh`,
  `scripts/ci/apt-install.sh`, `scripts/package-linux.sh` or `scripts/check.sh`.
- A change to `ci.yml`, `.github/actions/` or `scripts/ci/changed_areas.py` runs
  all areas.

The changed files are a pull request's whole diff against its base (not its
latest push), or what a push to `main` added. Manual runs, and runs where the
files cannot be determined, run everything. To see the verdict for a branch
before pushing:

```sh
python3 scripts/ci/changed_areas.py --base origin/main
```

A new place where Rust reads a file from outside `crates/` and `apps/cypher/`
needs no change unless it lies under one of the skipped directories; then add
it to `RUST_READS`. `test_changed_areas.py` fails when an `include_str!`,
`include_bytes!` or `env!("CARGO_MANIFEST_DIR")` relative path in a headless
crate reaches into a skipped directory (or `crates/ui/` / `packaging/`) without
being covered, when `apps/edge/` reads outside `protocol/`, or when
`pi-runtime/` reads an external file not covered by `RUNTIME`.

A newer push cancels a pull request's run in progress. Runs on `main` are never
cancelled, so every commit there gets a verdict.

### Build cache

The Rust jobs (`Lint and test (Linux)` and `Lint and test (macOS)`) start with
`.github/actions/setup-rust`, which installs the toolchain pinned in
`rust-toolchain.toml` and restores the job's dependency cache
(`Swatinem/rust-cache`). Consolidating CI into one Linux Rust job and one macOS
job keeps CI to 2 Cargo caches instead of 5, reducing pressure on GitHub's
10 GB cache limit. Workspace crates are not cached and are rebuilt on every
run.

- **Only `main` saves a cache.** A cache saved from a pull request or a tag is
  visible to that ref alone and counts against the repository's 10 GB, where it
  pushes out the caches every ref can use. A pull request that changes
  `Cargo.lock` therefore rebuilds the changed dependencies on each push until it
  merges.
- **The pinned toolchain is the only one installed.** rust-cache hashes every
  installed toolchain into its key, and the runner image carries its own stable
  Rust that GitHub updates on its own schedule. Left installed, each image
  update starts every job from a cold cache (a 25-minute macOS build) although
  nothing the build uses has changed.
- **Release (macOS)** restores what a manual run of that workflow on `main` left
  behind; a tag never saves. Run it manually on `main` after a large dependency
  change to keep the release build warm.
- **Release (Linux)** runs the `cypher` and `cypher-update` unit tests with
  `--release` right after `scripts/package-linux.sh` so the container reuses the
  freshly compiled release profile instead of building an uncached dev profile
  from scratch.
- **Release (iOS)** does a read-only restore of the SwiftPM package checkout
  cache (`target/ios-unit-tests/SourcePackages`, warmed by `ci.yml` on `main`)
  and passes `-clonedSourcePackagesDirPath` to `xcodebuild archive`; tag runs
  never save new caches.
- CI builds workspace crates without debug info (`CARGO_PROFILE_DEV_DEBUG=0`),
  about a tenth off the build. A failing test still reports its file and line;
  set `RUST_BACKTRACE=1` locally for a full backtrace.

### Conventions

- Files are named for what they do: `ci.yml`, `deploy.yml`, `release-<target>.yml`.
  Workflow and job names are title case, with the platform in parentheses.
- Every step has a `name` that says what it does, in the imperative.
- Keys come in one order: `name`, `on`, `permissions`, `concurrency`, `env`,
  `jobs`; in a job `name`, `needs`, `if`, `runs-on`, `timeout-minutes`, then the
  rest.
- Setup that several jobs share lives in a composite action under
  `.github/actions/`.
- Tool versions have one home each: `rust-toolchain.toml`, `.node-version`,
  `.xcode-version`. Workflows read them rather than repeating a number.
- Actions are pinned by commit, with the release in a trailing comment.

## Independent platform releases

Every platform builds, publishes and is checked for updates on its own. There is
no workflow that releases two platforms together, and no release path that runs
from a developer machine.

| Platform | Tag | Channel | Update check |
| --- | --- | --- | --- |
| Linux | `cypher-linux-v<version>-b<build>` | `releases/linux/*` | client polls `linux/manifest.json` |
| macOS | `cypher-macos-v<version>-b<build>` | `releases/macos/*` | client polls `macos/manifest.json` |
| iOS | `cypher-ios-v<version>-b<build>` | TestFlight | the App Store, not our channel |
| Runtime | `pi-runtime-v<version>` | `releases/runtimes/pi/*` | devices poll `runtimes/pi/manifest.json` |

**Versions.** Linux and macOS are the same Rust binary and share one version,
`[workspace.package].version`. They publish *independently in time*, each
carrying its own **build number**, so `0.3.8 (1)` on Linux and `0.3.8 (2)` on
macOS are a normal, expected state — as is Linux sitting on `0.3.8` while macOS
has moved to `0.3.9`. iOS and the Runtime keep entirely independent version
series, as they already did.

**Artifact names.** Build 1 keeps the historic name (`cypher-0.3.8-linux-x86_64.tar.gz`).
A re-cut changes the bytes, so it must change the immutable object name and
becomes `cypher-0.3.8-b2-linux-x86_64.tar.gz`. Clients read the exact name from
their channel manifest's `roles` map rather than rebuilding it from the version.

**Already-installed clients.** A client released before the split polls the
shared `manifest.json`/`latest.txt` and rebuilds the artifact name from the
version alone. Those pointers are therefore only ever moved to a version that
**every** desktop platform covers **at build 1**, where the historic names
exist. The moment either platform re-cuts a version, the shared channel holds
still rather than pointing at a superseded build; it resumes at the next fully
covered version. The shared channel is never rolled back. This is enforced in
`legacy_value()` and covered by tests.

**How quickly a release arrives.** Clients poll their own channel hourly
(`CHECK_INTERVAL`), retry a failed check after 30 minutes, and check 20 seconds
after launch. They also check on the rising edge of window activation
(`UpdateOnActivation`), rate-limited to once per 5 minutes by the engine
(`ACTIVATION_COOLDOWN`), so a release published while the user was away is
noticed when they come back rather than at the next tick. The manifest is served
with `max-age=60`, so this costs little. "Check for Updates" remains the
immediate, user-driven path.

**One-time bootstrap.** A client released *before* per-platform channels existed
reads only the shared pointers, so it cannot see a single-platform release. To
start benefiting, publish one **fully covered** version — push both
`cypher-linux-v<version>-b1` and `cypher-macos-v<version>-b1`. That advances the
shared pointers under the rule above, the fleet updates to a per-platform-aware
client, and every later release can target one platform alone. This cannot be
retrofitted: a legacy client rebuilds the artifact name from the version and
sends no platform hint the worker could branch on.

**Publisher isolation.** A platform publish may write only its own
`<platform>/manifest.json`, `<platform>/latest.txt` and `<platform>/stem.txt`,
plus the shared pointers under the rule above. It never writes another
platform's channel and never republishes the Runtime. A Runtime publish moves
only `runtimes/pi/manifest.json`, and its `minimumCypherVersion` is checked
against the **oldest** published desktop channel, so a Runtime cannot reach a
platform still sitting behind it.

`<platform>/stem.txt` exists for the shell installer: `latest.txt` stays a bare
version so it can be compared numerically, and the artifact stem is published
separately rather than parsed out of JSON in POSIX `sh`.

The Rust toolchain is pinned in `rust-toolchain.toml` and Node in `.node-version`
(the Node `pi-runtime/release.json` bundles; a test keeps the two equal).
Worker deployments use Wrangler from `apps/edge/package-lock.json`, not a floating
`npx wrangler@4`. Actions are pinned by commit.

**Ubuntu packages.** The `ubuntu:20.04` containers (the Linux release build and the
installer test) install packages with `scripts/ci/apt-install.sh`, inlined in
`release-linux.yml` because nothing is checked out yet: Ubuntu's servers with retries first, then
fallback mirrors for the container's architecture. apt verifies every package against
Ubuntu's archive keys, so a mirror is trusted only to be reachable. The `setup-rust` action installs
only the build tools GitHub's runner image lacks, normally none. On 2026-11-11 the runners
could not resolve `archive.ubuntu.com` for hours, which failed every Linux job that ran
`apt-get`.

`deploy.yml` and the Publish jobs of `release-linux.yml`, `release-macos.yml` and
`release-pi-runtime.yml` share the
**`cypher-production`** concurrency group with `queue: max` and no cancellation
of running jobs. GitHub.com supports
up to 100 pending entries; dispatch order is not a version-order guarantee.
Publication therefore independently rejects version regressions.

Actionlint 1.7.12 does not yet recognize GitHub's `concurrency.queue`. The lint
wrapper exempts only that unknown-key diagnostic, and `workflow_policy.py`
strictly verifies the permitted queue/group/cancellation fields. Other syntax
and expression diagnostics remain fatal.

## Required credentials and deployment status

Configure **`CLOUDFLARE_API_TOKEN`** through repository **Settings → Secrets and
variables → Actions**. Restrict it to the configured account and
`letscypher.app` zone. It needs the permissions used by the existing workers:
Workers Scripts edit, Workers Routes edit, Workers R2 Storage edit, and the zone
read access required to resolve the configured zone routes.

The account ID remains the one in the committed Wrangler configurations. The
release bucket is `cypher-releases`; the publisher does not create buckets or
rename workers/Durable Objects.

Missing credentials fail the deployment/release preflight with **NOT DEPLOYED**
or **NOT PUBLISHED**. A green test workflow does not mean a successful deployment.
Neither scripts nor CI read local Wrangler credentials or upload local secrets.

GitHub provides `github.token` to the publish step with `contents: write`;
build/test jobs have only `contents: read`. Developer ID signing and Apple
notarization remain optional and use the existing `MACOS_CERT_*` and `AC_API_*`
secrets. Without these, the macOS package is ad-hoc signed, not notarized.

### iOS / TestFlight secrets

`release-ios.yml` needs an iOS **distribution** identity, which is a different
certificate from the macOS Developer ID one. Configure in **Settings → Secrets
and variables → Actions**:

| Secret | What it is |
| --- | --- |
| `IOS_DIST_CERT_P12` | base64 of the **Apple Distribution** `.p12` (certificate **and** private key) |
| `IOS_DIST_CERT_PASSWORD` | the password set when exporting that `.p12` |
| `IOS_PROVISIONING_PROFILE` | base64 of `Cypher iOS App Store Distribution 2026.mobileprovision` |

`AC_API_KEY_P8`, `AC_API_KEY_ID` and `AC_API_ISSUER_ID` are **already**
configured for macOS notarization and are reused for the TestFlight upload; the
same key authenticates both. No new App Store Connect key is needed.

The macOS `MACOS_CERT_P12` is a Developer ID Application certificate and cannot
sign an iOS App Store build. Export the Apple Distribution identity from
Keychain Access on the Mac that holds its private key:

```sh
# On the Mac that already has the key (Keychain Access > My Certificates >
# "Apple Distribution: ..." > Export as .p12), then:
base64 -i dist.p12 | pbcopy        # paste into IOS_DIST_CERT_P12
base64 -i profile.mobileprovision | pbcopy  # paste into IOS_PROVISIONING_PROFILE
```

The workflow imports the identity into an **ephemeral keychain** on the runner,
verifies it really is an Apple Distribution identity, archives, exports, and
runs `scripts/ci/ios-verify.py` over the resulting package before any upload:
bundle id, version/build against the tag, arm64, production APNs,
`get-task-allow` absent, `beta-reports-active`, a distribution profile with no
device list, the privacy manifest, and a strict deep signature. The existence of
an IPA is never taken as proof of correctness.

Upload is where `release-ios.yml` stops. Tester groups, public links and App Store
review submission remain separate, explicit actions. Export compliance is
declared in `Info.plist` (`ITSAppUsesNonExemptEncryption = NO`), so App Store
Connect no longer asks per build.

## Deployment gate

`deploy.yml` runs `release.py check-deploy` before deploying the Edge, because the Worker
embeds the Linux installer, which must find a release it can install. The gate resolves the
channel exactly as `install.sh` does: it reads `linux/manifest.json`, `linux/latest.txt`
and `linux/stem.txt`, falling back to the shared `manifest.json`/`latest.txt` when there is
no Linux channel. It requires them to agree, and verifies that both Linux archives of the
published build and their matching `.sha256` files exist. It also requires the channel
version to be at least the installer's `MINIMUM_SETUP_VERSION` (the first client with
`cypher setup`). A failed gate leaves the existing workers in place; publish a matching
Linux release instead of weakening the gate.

## Publication transaction and retries

`scripts/ci/release.py` is the single implementation used for validation,
readiness checking and publication.

Before **any remote write**, it verifies:

- Exact application and Runtime artifact set, with one Runtime per supported
  platform: macOS ARM64, Linux x86_64, Linux ARM64.
- Numeric versions, the pinned Runtime spec/release definition, and minimum app
  compatibility.
- The Runtime's pins: every `pi-runtime/package.json` dependency is an exact version
  its lockfile installs; each archive was built from that `package.json` and lockfile
  and installs every pinned version; its `plugins` are exactly the dependencies that
  are Pi packages (a `pi` object in the installed `package.json`). Nothing is listed
  by hand except `@earendil-works/pi-coding-agent`, whose version is `piVersion`.
- Actual file sizes and SHA-256 values, safe archive entries/links, and agreement
  between `runtime.json` inside each archive and its external metadata.
- Existing R2 application/Runtime channel versions and GitHub latest release;
  older releases cannot replace newer ones.
- Existing immutable objects and GitHub assets; a different digest under the
  same name is an error, not an overwrite.
- The tag still resolves to the checked-out build commit.

The publish order is:

1. Create/resume a **private GitHub draft**, upload and verify its assets.
2. Upload missing immutable R2 artifacts, `.sha256` files, and versioned manifests.
3. Recheck that the channel was not changed while uploading.
4. Update Runtime manifest, application manifest, then `latest.txt`; read each
   back to verify it.
5. Make the GitHub release public **last**.

Network failure may leave unreferenced immutable objects or a private draft, but
does not expose a new public GitHub release early. A retry with the same artifacts
reuses matching objects and can finish an interrupted pointer update.

Only zero-byte GitHub `starter` assets left by an interrupted upload in a private
draft owned by the **same release-plan fingerprint** are automatically removed.
User-authored drafts, unrelated assets and public assets are never overwritten.

For a failed release, prefer GitHub's **re-run failed jobs** so the successful
build artifacts are reused. Rebuilding a signed binary can change bytes; if
objects already exist with different hashes, bump the version instead. There is
no force/rollback/overwrite switch.

The production mutex serializes the supported CI writers. Manual simultaneous
R2/channel writes are outside this protocol; do not mix them with a running
publish. The publisher detects changed pointers before promotion, but does not
claim a distributed transaction across independent manual actors.

## Runtime versioning and reproducibility

`pi-runtime/release.json` pins the bundle revision, minimum Cypher version
and Node version. The minimum version does not automatically increase on every
application release. Bump the Runtime revision when changing bundle contents or
its compatibility requirements.

### Publishing a Runtime without an application release

Devices poll `releases/runtimes/pi/manifest.json` on their own and install a
newer Runtime whose `minimumCypherVersion` their client already satisfies, so a
curated-package refresh does not need an application version to reach the fleet.
Commit the new pin, then push `pi-runtime-v<version>` matching
`pi-runtime/release.json`.

`release.py publish-runtime` is the application publisher minus the application:
same artifact validation across all three platforms, same immutability and
rollback refusals, same production lock — but its plan contains only the Runtime
archives and `runtimes/pi/manifests/<version>.json`, and the only pointer it may
move is `runtimes/pi/manifest.json`. It reads `manifest.json` and `latest.txt`
to confirm they are unchanged before promotion and **never writes them**, needs
no `contents: write`, and publishes no GitHub release. A Runtime whose
`minimumCypherVersion` exceeds the **oldest** published desktop channel is
refused: a client on the platform still sitting behind it could not load it.

Keep the repository pin ahead of the channel. The Runtime now ships from exactly
one workflow — an application release no longer republishes it — so cutting a
Runtime from a commit whose `pi-runtime/release.json` is older than the
published Runtime is refused as a rollback; bump the pin on `main` rather than
reverting it.

`PI_RUNTIME_VERSION` remains a local packaging override; tagged publication must
match the committed release definition. Runtime tarballs normalize owners and
timestamps so rebuilding unchanged content does not change the archive hash.

Runtime smoke testing uses real RPC startup, a loopback-only provider fixture
and isolated settings. It checks the model and required commands, then repeats
startup with an intentionally broken extension and requires failure. It never
uses `pi --help` as a plugin-health check, sends an LLM prompt, uses system Pi,
or requires real provider credentials. Linux additionally runs this test on
Ubuntu 20.04 / glibc 2.31.

## Local checks

`bash scripts/check.sh <stage>` runs the same checks as CI
([Development](../development/README.md#checks) lists the stages). The release
tooling has read-only checks of its own:

```sh
node scripts/ci/pi-runtime-smoke.mjs /path/to/extracted/runtime
python3 scripts/ci/release.py validate-platform --platform linux \
  --dist /path/to/artifacts --version 0.3.41 --build 1 --out /tmp/release-plan
python3 scripts/ci/release.py validate-runtime \
  --dist /path/to/artifacts --version 1.0.1.3 --out /tmp/runtime-plan
python3 scripts/ci/release.py check-deploy
```

Only `publish-platform`, `publish-runtime` and `prune-releases --apply` perform
remote writes. The publish actions require the tagged push Actions context and
explicit credentials; local validation/readiness checks are read-only.
