#!/usr/bin/env bash
# 3-layer automated macOS Computer Use E2E verification runner.
#
#   bash scripts/test-computer-use-e2e.sh [--layer1] [--layer2] [--layer3] [--all]
#                                         [--harness agy|claude|all]
#                                         [--runtime-dir /path/to/staged-runtime]
#
# Isolation guarantees:
# - Compiles the disposable CuTestTarget.app fixture into a fresh /tmp directory.
# - Never touches /Applications/Cypher.app, ~/.cypher, ~/Applications/Cypher Dev*.app,
#   ~/.cypher-development, or personal apps (e.g. Apple Notes).
# - Stages a fresh Pi Runtime into /tmp for Layer 3 unless --runtime-dir is supplied.
# - Cleans up all temporary build artifacts on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "Computer Use macOS E2E requires macOS (Darwin)." >&2
  exit 1
fi

RUN_LAYER1=0
RUN_LAYER2=0
RUN_LAYER3=0
HARNESS_MODE="${CYPHER_CU_E2E_HARNESS:-all}"
RUNTIME_DIR="${CYPHER_PI_RUNTIME_DIR:-}"

if [[ $# -eq 0 ]]; then
  RUN_LAYER1=1
  RUN_LAYER2=1
  RUN_LAYER3=1
else
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --layer1) RUN_LAYER1=1; shift ;;
      --layer2) RUN_LAYER2=1; shift ;;
      --layer3) RUN_LAYER3=1; shift ;;
      --all) RUN_LAYER1=1; RUN_LAYER2=1; RUN_LAYER3=1; shift ;;
      --harness)
        shift
        [[ $# -gt 0 ]] || { echo "--harness requires a value (agy|claude|all)" >&2; exit 2; }
        HARNESS_MODE="$1"
        shift
        ;;
      --runtime-dir)
        shift
        [[ $# -gt 0 ]] || { echo "--runtime-dir requires a path" >&2; exit 2; }
        RUNTIME_DIR="$1"
        shift
        ;;
      -h | --help)
        sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
      *)
        echo "Unknown argument: $1" >&2
        exit 2
        ;;
    esac
  done
fi

if [[ "$RUN_LAYER1" -eq 0 && "$RUN_LAYER2" -eq 0 && "$RUN_LAYER3" -eq 0 ]]; then
  RUN_LAYER1=1
  RUN_LAYER2=1
  RUN_LAYER3=1
fi

CARGO="${CARGO:-cargo}"
# Resolve /tmp -> /private/tmp so npm 11 does not mistake a symlinked --prefix
# for an extra root dependency and reject a valid package-lock.json.
WORK_TMP="$(cd "$(mktemp -d /tmp/cu-e2e-run-XXXXXX)" && pwd -P)"
cleanup() {
  rm -rf "$WORK_TMP"
}
trap cleanup EXIT

build_cu_test_target() {
  if [[ -n "${CYPHER_CU_TEST_TARGET_DIR:-}" ]] && \
     [[ -x "$CYPHER_CU_TEST_TARGET_DIR/CuTestTarget.app/Contents/MacOS/CuTestTarget" ]] && \
     [[ -x "$CYPHER_CU_TEST_TARGET_DIR/CuDecoyFrontApp.app/Contents/MacOS/CuDecoyFrontApp" ]] && \
     [[ -x "$CYPHER_CU_TEST_TARGET_DIR/overlay-bin/NotificationCenter" ]]; then
    echo "+ Reusing prebuilt CuTestTarget + CuDecoyFrontApp bundles: $CYPHER_CU_TEST_TARGET_DIR"
    return
  fi

  local target_root="$WORK_TMP/target-bundle"
  local app_contents="$target_root/CuTestTarget.app/Contents"
  local macos_dir="$app_contents/MacOS"
  local decoy_contents="$target_root/CuDecoyFrontApp.app/Contents"
  local decoy_macos_dir="$decoy_contents/MacOS"
  local overlay_dir="$target_root/overlay-bin"
  local modcache="${CYPHER_CU_SWIFT_MODCACHE:-/tmp/cu-e2e-swift-modcache}"

  mkdir -p "$macos_dir" "$decoy_macos_dir" "$overlay_dir" "$modcache"
  cat >"$app_contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>CuTestTarget</string>
    <key>CFBundleExecutable</key>
    <string>CuTestTarget</string>
    <key>CFBundleIdentifier</key>
    <string>ai.mvp-lab.cypher.test.CuTestTarget</string>
    <key>CFBundleName</key>
    <string>CuTestTarget</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSUIElement</key>
    <false/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

  echo "+ Compiling CuTestTarget.swift -> $macos_dir/CuTestTarget"
  xcrun swiftc -Onone \
    -module-cache-path "$modcache" \
    -framework AppKit \
    -framework CoreGraphics \
    "$ROOT/scripts/cu-e2e/CuTestTarget.swift" \
    -o "$macos_dir/CuTestTarget"

  cp "$macos_dir/CuTestTarget" "$overlay_dir/NotificationCenter"
  chmod +x "$macos_dir/CuTestTarget" "$overlay_dir/NotificationCenter"

  cat >"$decoy_contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>CuDecoyFrontApp</string>
    <key>CFBundleExecutable</key>
    <string>CuDecoyFrontApp</string>
    <key>CFBundleIdentifier</key>
    <string>ai.mvp-lab.cypher.test.CuDecoyFrontApp</string>
    <key>CFBundleName</key>
    <string>CuDecoyFrontApp</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSUIElement</key>
    <false/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

  echo "+ Compiling CuDecoyFrontApp.swift -> $decoy_macos_dir/CuDecoyFrontApp"
  xcrun swiftc -Onone \
    -module-cache-path "$modcache" \
    -framework AppKit \
    -framework CoreGraphics \
    "$ROOT/scripts/cu-e2e/CuDecoyFrontApp.swift" \
    -o "$decoy_macos_dir/CuDecoyFrontApp"
  chmod +x "$decoy_macos_dir/CuDecoyFrontApp"

  export CYPHER_CU_TEST_TARGET_DIR="$target_root"
}

stage_isolated_runtime() {
  if [[ -n "$RUNTIME_DIR" ]]; then
    echo "+ Using provided staged Pi Runtime: $RUNTIME_DIR"
    export CYPHER_PI_RUNTIME_DIR="$RUNTIME_DIR"
    return
  fi

  local stage="$WORK_TMP/pi-runtime-stage"
  local spec="$ROOT/pi-runtime"
  echo "+ Staging isolated v2 Pi Runtime from current worktree into $stage"
  mkdir -p \
    "$stage/bin" "$stage/defaults" "$stage/extensions" "$stage/skills" \
    "$stage/policy" "$stage/tools" "$stage/features" "$stage/agents" \
    "$stage/claude-driver" "$stage/agy-driver" "$stage/agy-plugin/scripts" \
    "$stage/npm"
  cp "$spec"/extensions/*.ts "$stage/extensions/"
  cp -R "$spec/skills/ask-user" "$stage/skills/"
  cp "$spec"/policy/*.ts "$stage/policy/"
  cp "$spec"/tools/*.ts "$spec"/tools/*.md "$stage/tools/"
  cp "$spec"/features/*.ts "$stage/features/"
  cp "$spec"/agents/*.md "$stage/agents/"
  cp "$spec"/claude-driver/*.ts "$spec/claude-driver/main.mjs" \
    "$spec/claude-driver/package.json" "$spec/claude-driver/models.json" "$stage/claude-driver/"
  cp "$spec"/agy-driver/*.ts "$spec/agy-driver/main.mjs" "$spec/agy-driver/hook-bridge.mjs" \
    "$spec/agy-driver/hook-watchdog.mjs" "$spec/agy-driver/mcp-bridge.mjs" \
    "$spec/agy-driver/package.json" "$stage/agy-driver/"
  cp "$spec/agy-plugin/plugin.json" "$spec/agy-plugin/hooks.json" "$stage/agy-plugin/"
  cp "$spec/agy-plugin/scripts/gate.sh" "$stage/agy-plugin/scripts/"
  cp "$spec/provider-service.mjs" "$spec/model-service.mjs" "$spec/pi-worker.mjs" \
    "$spec/session-context.ts" "$spec/session-pgroups.ts" "$stage/"

  cp "$spec/package.json" "$spec/package-lock.json" "$spec/.npmrc" "$stage/npm/"
  npm ci --prefix "$stage/npm" --omit=dev --ignore-scripts
  ln -s "npm/node_modules/@earendil-works/pi-coding-agent" "$stage/pi"

  local node_exe
  node_exe="$(node -p 'process.execPath')"
  cp "$node_exe" "$stage/bin/node"
  chmod 755 "$stage/bin/node"
  cat >"$stage/bin/pi" <<'EOF'
#!/usr/bin/env sh
set -eu
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
ROOT_DIR="$(dirname "$HERE")"
exec "$HERE/node" "$ROOT_DIR/pi/dist/cli.js" "$@"
EOF
  chmod 755 "$stage/bin/pi"
  printf '{\n  "packages": []\n}\n' >"$stage/defaults/settings.json"
  printf '{\n  "version": "e2e-local"\n}\n' >"$stage/runtime.json"

  echo "+ Staged Pi Runtime ready: $stage"
  export CYPHER_PI_RUNTIME_DIR="$stage"
}

if [[ "$RUN_LAYER1" -eq 1 ]]; then
  echo "=== Layer 1: Native Obj-C FFI Contract Tests (cypher-desktop-control) ==="
  "$CARGO" test --locked -p cypher-desktop-control
fi

if [[ "$RUN_LAYER2" -eq 1 || "$RUN_LAYER3" -eq 1 ]]; then
  build_cu_test_target
fi

if [[ "$RUN_LAYER2" -eq 1 ]]; then
  echo "=== Layer 2: Real macOS GUI Primitives Closed Loop (CuTestTarget) ==="
  "$CARGO" test --locked --no-default-features -p cypher-engine --test it \
    computer_use_live::layer2_real_macos_gui_primitives_closed_loop \
    -- --ignored --nocapture --test-threads=1
fi

if [[ "$RUN_LAYER3" -eq 1 ]]; then
  echo "=== Layer 3: Real Full-Agent E2E Closed Loop (CuTestTarget, harness=$HARNESS_MODE) ==="
  stage_isolated_runtime
  CYPHER_CU_E2E_HARNESS="$HARNESS_MODE" \
    "$CARGO" test --locked --no-default-features -p cypher-engine --test it \
    computer_use_live::layer3_real_llm_desktop_run_closed_loop \
    -- --ignored --nocapture --test-threads=1
fi

echo "=== Computer Use macOS E2E complete ==="
