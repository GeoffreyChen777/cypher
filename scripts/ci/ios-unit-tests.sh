#!/usr/bin/env bash
# Run hosted unit tests and one real, offline app launch on an iPhone simulator.
#
#   bash scripts/ci/ios-unit-tests.sh
#
# IOS_SIMULATOR=<name or UDID> picks the simulator; otherwise an available
# iPhone is used, preferring one that is shut down. Keychain tests need the
# ad-hoc signed test host (apps/ios/README.md). Build products go to
# target/ios-unit-tests.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
# shellcheck source=cache-env.sh
source scripts/ci/cache-env.sh
if cypher_cache_enabled ios; then
  exec python3 scripts/ci/build_cache.py run ios bash scripts/ci/ios-unit-tests.sh
fi
simulator="${IOS_SIMULATOR:-}"
if [[ -z "$simulator" ]]; then
  simulator="$(xcrun simctl list devices available --json | python3 -c '
import json, sys
devices = json.load(sys.stdin)["devices"]
iphones = [device for runtime in sorted(devices, reverse=True) if ".iOS-" in runtime
           for device in devices[runtime] if device["name"].startswith("iPhone")]
# Prefer a shut-down simulator so a booted one in use stays untouched.
iphones.sort(key=lambda device: device["state"] != "Shutdown")
if not iphones:
    sys.exit("no available iPhone simulator")
print(iphones[0]["udid"])
')"
fi
if [[ "$simulator" =~ ^[0-9A-Fa-f-]{36}$ ]]; then
  destination="platform=iOS Simulator,id=$simulator"
else
  destination="platform=iOS Simulator,name=$simulator"
fi
echo "destination: $destination"
common=(
  -project apps/ios/Cypher.xcodeproj -destination "$destination"
  -derivedDataPath "${IOS_TEST_DERIVED_DATA:-target/ios-unit-tests}"
  -disableAutomaticPackageResolution -onlyUsePackageVersionsFromResolvedFile
  CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=-
)
if [[ -n "${CYPHER_SPM_CACHE:-}" ]]; then
  common+=(-clonedSourcePackagesDirPath "$CYPHER_SPM_CACHE")
fi
# Manual full CI also compiles unit tests against the non-DEBUG Dev app.
if [[ "${CYPHER_STRESS_TESTS:-0}" == 1 ]]; then
  xcodebuild "${common[@]}" -scheme CypherDev -only-testing:CypherTests build-for-testing
fi
xcodebuild "${common[@]}" -scheme Cypher -skip-testing:CypherTests/AppLaunchTests test

# Clear any lingering hosted-test process and wait for simulator services to
# settle before relaunching the same bundle ID in a fresh process; avoids
# CoreSimulator's `No such process` launch-handover race on Xcode 27.
if [[ "$simulator" =~ ^[0-9A-Fa-f-]{36}$ ]]; then
  xcrun simctl terminate "$simulator" ai.mvp-lab.cypher.ios >/dev/null 2>&1 || true
  xcrun simctl bootstatus "$simulator" -b >/dev/null 2>&1 || true
fi

# Reuse the same products in a fresh process. This scheme runs the actual
# app with an offline route, not the blank host or an external UI driver.
xcodebuild "${common[@]}" -scheme CypherLaunch \
  -only-testing:CypherTests/AppLaunchTests test-without-building