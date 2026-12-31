#!/usr/bin/env bash
# Single entry point for the checks CI runs; each CI step calls one stage.
#
#   bash scripts/check.sh <stage>...
#
# Stages:
#   fmt          cargo fmt --check
#   lint         scripts-lint and rust-lint
#   scripts-lint crate layering, Python byte-compile, shell syntax and
#                ShellCheck, and node --check
#   rust-lint    clippy over the headless crate set
#   rust         rust-test and rust-build
#   rust-test    the headless crate tests
#   rust-vectors Rust counterpart for Swift-only protocol changes
#   rust-build   the development-profile suites, the headless build and its CLI
#                tests
#   edge         apps/edge typecheck, unit and workerd tests
#   scripts      script, release and installer tests; documentation links
#   runtime      the Pi runtime suites that need no staged runtime
#   workflows    actionlint and the workflow policy (downloads actionlint)
#   macos        macOS only: macos-lint and macos-test
#   macos-lint   workspace clippy (gpui included)
#   macos-test   icon, desktop UI (cypher-ui) tests, and desktop-control release link
#   macos-vectors  standalone Swift counterpart for Rust-only protocol changes
#   ios          iOS (macOS only): ios-lint and ios-test with the Xcode pinned
#                in .xcode-version
#   ios-lint     swift-format lint (strict) over the iOS app and tests
#   ios-test     simulator unit tests and an offline launch with the pinned Xcode
#   all          fmt lint rust edge scripts runtime workflows, plus macos on macOS
#
# CI consolidates checks into six jobs that each depend only on Changed areas:
# Repo checks (workflows, scripts-lint, scripts, and conditional edge, runtime
# and installer), Runtime sandbox (Linux x64/arm64), Lint and test (Linux)
# (fmt, rust-lint, rust-test, rust-build and conditional rust-vectors on one
# Cargo cache), Lint and test (macOS) (fmt, macos-lint, macos-test and
# conditional macos-vectors on one Cargo cache, entering the macos-26 queue
# immediately with no Linux pre-gate) and Lint and test (iOS) (ios-lint and
# ios-test).
#
# On a Mac, scripts/check-linux.sh runs the Linux-dependent stages in Docker.
#
# CARGO, PYTHON and NODE override the tools used (for example a wrapper that
# serializes heavy builds).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=ci/cache-env.sh
source scripts/ci/cache-env.sh

CARGO="${CARGO:-cargo}"
PYTHON="${PYTHON:-python3}"
NODE="${NODE:-node}"

# Crates that build without gpui; the Linux CI jobs lint and test exactly this set.
HEADLESS=(-p cypher -p cypher-env -p cypher-proto -p cypher-doc -p cypher-sync
  -p cypher-net -p cypher-harness -p cypher-engine -p cypher-rpc -p cypher-update -p cypher-syntax
  -p cypher-secrets -p cypher-trust -p cypher-desktop-control -p cypher-e2e)

run() {
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::group::$*"; else echo "+ $*"; fi
  "$@"
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::endgroup::"; fi
}

# each <pathspec> <command...>: run the command once per tracked matching file.
each() {
  local spec="$1"
  shift
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::group::$* <$spec>"; else echo "+ $* <$spec>"; fi
  git ls-files -z -- "$spec" | xargs -0 -n 1 "$@"
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::endgroup::"; fi
}

stage_fmt() {
  run "$CARGO" fmt --all --check
}

stage_scripts_lint() {
  run "$PYTHON" scripts/ci/check-crate-layers.py
  run "$PYTHON" -W error -m compileall -q scripts
  each 'scripts/*.sh' bash -n
  run sh -n apps/edge/src/install.sh
  each '*.mjs' "$NODE" --check
  run bash scripts/ci/shellcheck.sh
}

stage_rust_lint() {
  run "$CARGO" clippy --locked --no-default-features "${HEADLESS[@]}" --all-targets -- -D warnings
}

stage_lint() {
  stage_scripts_lint
  stage_rust_lint
}

# Every headless crate in one invocation, so each is compiled once.
# cypher-sync's registry transport suites need its in-process server.
# --no-fail-fast: every test binary runs and reports even after one fails,
# so one failure (a flake) never hides another; the stage still fails. No
# retries (docs/development/flaky-tests.md).
stage_rust_test() {
  run "$CARGO" test --locked --no-fail-fast --no-default-features "${HEADLESS[@]}" \
    --features cypher-sync/mock-server
}

stage_rust_vectors() {
  run "$CARGO" test --locked --no-default-features --lib --tests \
    -p cypher-sync -p cypher-doc -p cypher-trust -p cypher-e2e -p cypher-proto -- vector
}

stage_rust_build() {
  local target_dir="${CARGO_TARGET_DIR:-$ROOT/target}"
  # Both development suites select the same packages and features; running
  # them in one invocation builds and tests all 7 cases in a single pass.
  run "$CARGO" test --locked --no-fail-fast --no-default-features -p cypher -p cypher-engine \
    --features cypher/development --lib --test development_profile \
    -- development_profile_tests development_auth_tests
  run "$CARGO" build --locked --no-default-features -p cypher
  run "$PYTHON" scripts/ci/check-production-profile.py "$target_dir/debug/cypher"
  run "$PYTHON" scripts/tests/test-linux-cli.py --binary "$target_dir/debug/cypher"
}

stage_rust() {
  stage_rust_test
  stage_rust_build
}

stage_edge() {
  [[ -d apps/edge/node_modules ]] || run npm ci --prefix apps/edge
  run npm --prefix apps/edge run typecheck
  run npm --prefix apps/edge test
}

# This guard walks all source trees, including Swift and web changes which
# skip cargo test. Compile the exact same std-only test without the workspace.
check_source_policy() (
  local out
  out="$(mktemp -d)"
  trap 'rm -rf "$out"' EXIT
  CARGO_MANIFEST_DIR="$ROOT/crates/harness" run rustc --edition 2024 --test \
    crates/harness/tests/it/agy_never_names_credentials.rs -o "$out/source-policy"
  run "$out/source-policy"
)

stage_scripts() {
  check_source_policy
  run "$PYTHON" -m unittest discover -s scripts/ci -p 'test_*.py'
  run "$PYTHON" scripts/ci/check-test-sleeps.py
  run "$PYTHON" scripts/ci/check-production-profile.py
  run "$PYTHON" scripts/tests/test-linux-cli.py
  run "$PYTHON" scripts/tests/test-cf-usage.py
  run "$NODE" --test scripts/tests/test-landing.mjs
  run bash scripts/tests/test-check-linux-abi.sh
  run "$PYTHON" scripts/tests/check-doc-links.py
}

stage_runtime() {
  # node --test only: the pure suites import their sources directly (Node
  # type stripping) and need neither an install nor a staged runtime.
  run npm --prefix pi-runtime test
  # The workspace tools the engine embeds (crates/harness/src/pi).
  run "$NODE" --test crates/harness/src/pi/bot-tools.test.mjs
  run "$NODE" --test crates/harness/src/pi/memory.test.mjs
  run "$NODE" --test crates/harness/src/pi/desktop-tools.test.mjs
}

stage_workflows() {
  run bash scripts/ci/actionlint.sh
}

require_macos() {
  [[ "$(uname -s)" == Darwin ]] || { echo "the $1 stage needs a macOS host" >&2; return 1; }
}

stage_macos_lint() {
  require_macos macos-lint
  run "$CARGO" clippy --workspace --all-targets --locked -- -D warnings
  run "$CARGO" clippy --locked -p cypher-ui -p cypher --features cypher/dev-capture -- -D warnings
}

stage_macos_test() {
  require_macos macos-test
  run bash scripts/tests/test-macos-icon.sh
  run "$CARGO" test --locked --no-fail-fast -p cypher-ui --lib
  run "$CARGO" test --locked --release --no-run -p cypher-desktop-control --test desktop_control_tests
}

stage_macos_vectors() (
  require_macos macos-vectors
  local out
  out="$(mktemp -d)"
  trap 'rm -rf "$out"' EXIT
  run xcrun swiftc -module-cache-path "$out/module-cache" apps/ios/Cypher/Sync/ChatFrames.swift apps/ios/Cypher/Sync/StreamPreview.swift \
    apps/ios/Cypher/Sync/PreviewProjection.swift scripts/tests/stream-preview-vectors.swift \
    -o "$out/preview-vectors"
  run "$out/preview-vectors" protocol/vectors/stream-preview-v1.json \
    protocol/vectors/preview-reducer-v1.json
  run xcrun swiftc -module-cache-path "$out/module-cache" apps/ios/Cypher/Sync/DeviceTrust.swift \
    scripts/tests/device-trust-vectors.swift -o "$out/trust-vectors"
  run "$out/trust-vectors" protocol/vectors/device-trust-v1.json
  run xcrun swiftc -module-cache-path "$out/module-cache" apps/ios/Cypher/Sync/CommandSignature.swift \
    scripts/tests/command-signing-vectors.swift -o "$out/command-vectors"
  run "$out/command-vectors" protocol/vectors/command-signing-v1.json
  # End-to-end keys and envelopes; Argon2 is the vendored reference C.
  local argon2=apps/ios/Cypher/Vendor/Argon2 source
  mkdir -p "$out/argon2"
  for source in "$argon2"/{argon2,core,encoding,ref,thread}.c "$argon2"/blake2/blake2b.c; do
    run xcrun clang -c -O2 -I "$argon2" "$source" -o "$out/argon2/$(basename "$source" .c).o"
  done
  run xcrun swiftc -module-cache-path "$out/module-cache" -import-objc-header "$argon2/Cypher-Bridging-Header.h" \
    apps/ios/Cypher/Sync/DeviceTrust.swift apps/ios/Cypher/Sync/E2EEnvelope.swift \
    apps/ios/Cypher/Sync/E2EKeys.swift apps/ios/Cypher/Sync/E2ERecovery.swift \
    apps/ios/Cypher/Sync/E2EFields.swift apps/ios/Cypher/Sync/E2EPolicy.swift \
    scripts/tests/e2e-vectors.swift "$out"/argon2/*.o -o "$out/e2e-vectors"
  run "$out/e2e-vectors" protocol/vectors/e2e-keys-v1.json protocol/vectors/e2e-rows-v1.json
  run xcrun swiftc -module-cache-path "$out/module-cache" \
    apps/ios/Cypher/Bots/BotModels.swift apps/ios/Cypher/Bots/BotRecords.swift \
    apps/ios/Cypher/Bots/BotRecordSet.swift apps/ios/Cypher/Bots/BotTopics.swift \
    apps/ios/Cypher/Bots/TopicPlain.swift apps/ios/Cypher/Bots/BotNetwork.swift \
    apps/ios/Cypher/Bots/MemoryModels.swift apps/ios/Cypher/Bots/ParallelTopics.swift \
    scripts/tests/work-v2-vectors.swift -o "$out/work-v2-vectors"
  run "$out/work-v2-vectors" protocol/vectors/work-v2-v1.json
)

stage_macos() {
  stage_macos_lint
  stage_macos_test
}

# The Xcode pinned in .xcode-version, as in CI: swift-format's output and
# the compiler's verdicts differ between toolchain versions.
select_ios_xcode() {
  local selected
  selected="$(bash scripts/ci/select-xcode.sh)" || return 1
  export DEVELOPER_DIR="${selected##*DEVELOPER_DIR=}"
}

stage_ios_lint() {
  select_ios_xcode
  run xcrun swift-format lint --strict --recursive --parallel apps/ios/Cypher apps/ios/CypherTests \
    apps/ios/CypherUITests
}

stage_ios_test() {
  select_ios_xcode
  run bash scripts/ci/ios-unit-tests.sh
}

stage_ios() {
  stage_ios_lint
  stage_ios_test
}

stage_all() {
  stage_fmt
  stage_lint
  stage_rust
  stage_edge
  stage_scripts
  stage_runtime
  stage_workflows
  if [[ "$(uname -s)" == Darwin ]]; then stage_macos; fi
}

[[ $# -gt 0 ]] || { awk 'NR > 1 && !/^#/ {exit} NR > 1' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
for stage in "$@"; do
  # The child has an explicit target, so it never re-enters the wrapper.
  # Keep the lease through tests and all follow-up uses of their binaries.
  case "$stage" in
    lint|rust-lint|rust|rust-test|rust-build|rust-vectors|macos|macos-lint|macos-test|all)
      if cypher_cache_enabled rust; then
        python3 scripts/ci/build_cache.py run verify bash scripts/check.sh "$stage"
        continue
      fi ;;
  esac
  case "$stage" in
    fmt | lint | scripts-lint | rust-lint | rust | rust-test | rust-build | edge | scripts | \
      runtime | workflows | macos | macos-lint | macos-test | macos-vectors | rust-vectors | \
      ios | ios-lint | ios-test | all)
      "stage_${stage//-/_}"
      ;;
    *) echo "unknown stage: $stage (run without arguments for the list)" >&2; exit 2 ;;
  esac
done
