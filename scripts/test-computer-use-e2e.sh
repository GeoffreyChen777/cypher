#!/usr/bin/env bash
# 3-layer automated macOS Computer Use E2E verification runner.
#
#   bash scripts/test-computer-use-e2e.sh [--layer1] [--layer2] [--layer3] [--all]
#                                         [--harness agy|claude|all]
#   bash scripts/test-computer-use-e2e.sh --schema-only  # no GUI or model
#
# Isolation guarantees:
# - Compiles the disposable CuTestTarget.app fixture into a fresh /tmp directory.
# - Never touches /Applications/Cypher.app, ~/.cypher, ~/Applications/Cypher Dev*.app,
#   ~/.cypher-development, or personal apps (e.g. Apple Notes).
# - Requires a dedicated GUI login for any desktop tests. Always builds from source.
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
SCHEMA_ONLY=0
unset CYPHER_PI_RUNTIME_DIR CYPHER_CU_TEST_TARGET_DIR

if [[ $# -eq 0 ]]; then
  echo "Choose --schema-only, --layer1, --layer2, --layer3 or --all." >&2; exit 2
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
      --schema-only) SCHEMA_ONLY=1; shift ;;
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

case "$HARNESS_MODE" in agy|claude|all) ;; *) echo "Invalid harness" >&2; exit 2;; esac
if ((SCHEMA_ONLY)); then
  ((RUN_LAYER1 + RUN_LAYER2 + RUN_LAYER3 == 0)) || exit 2
elif [[ "${CYPHER_CU_ISOLATED_DESKTOP:-}" != 1 ]] || ((RUN_LAYER1 + RUN_LAYER2 + RUN_LAYER3 == 0)); then
  echo "Live tests require an isolated macOS login and CYPHER_CU_ISOLATED_DESKTOP=1." >&2
  exit 2
fi
CARGO="${CARGO:-cargo}"
# Resolve /tmp -> /private/tmp so npm 11 does not mistake a symlinked --prefix
# for an extra root dependency and reject a valid package-lock.json.
WORK_TMP="$(cd "$(mktemp -d /tmp/cu-e2e-run-XXXXXX)" && pwd -P)"
child=""
cleanup() {
  if [[ -n "$child" ]]; then kill "$child" 2>/dev/null || true; wait "$child" 2>/dev/null || true; fi
  rm -rf "$WORK_TMP"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

run_layer() {
  local status=0
  "$@" &
  child=$!
  wait "$child" || status=$?
  child=""
  if ((status)); then echo "FAIL: Computer Use test gate" >&2; return "$status"; fi
}

stage_isolated_runtime() {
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
  cp "$spec/agy-plugin/plugin.json" "$spec/agy-plugin/hooks.json" "$spec/agy-plugin/mcp_config.json" "$stage/agy-plugin/"
  cp "$spec/agy-plugin/scripts/gate.sh" "$spec/agy-plugin/scripts/mcp.sh" "$stage/agy-plugin/scripts/"
  cp "$spec/provider-service.mjs" "$spec/model-service.mjs" "$spec/pi-worker.mjs" \
    "$spec/session-context.ts" "$spec/session-pgroups.ts" "$stage/"

  cp "$spec/package.json" "$spec/package-lock.json" "$spec/.npmrc" "$stage/npm/"
  npm ci --prefix "$stage/npm" --omit=dev --ignore-scripts --no-audit --no-fund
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

if ((SCHEMA_ONLY)); then
  stage_isolated_runtime
  CYPHER_PI_RUNTIME_STAGE="$CYPHER_PI_RUNTIME_DIR" run_layer node --test \
    --test-name-pattern='staged SDK adapter: every Claude tool|staged isolated Chrome:' \
    pi-runtime/claude-driver/driver.staged.test.mjs pi-runtime/agy-driver/runtime.staged.test.mjs
  exit
fi
export CYPHER_CU_RUN_ROOT="$WORK_TMP"
if [[ "$RUN_LAYER1" -eq 1 ]]; then
  echo "=== Layer 1: Native Obj-C FFI Contract Tests (cypher-desktop-control) ==="
  run_layer "$CARGO" test --locked -p cypher-desktop-control
fi


if [[ "$RUN_LAYER2" -eq 1 ]]; then
  echo "=== Layer 2: Real macOS GUI Primitives Closed Loop (CuTestTarget) ==="
  run_layer "$CARGO" test --locked --no-default-features -p cypher-engine --test it \
    computer_use_live::layer2_real_macos_gui_primitives_closed_loop \
    -- --ignored --nocapture --test-threads=1
fi

if [[ "$RUN_LAYER3" -eq 1 ]]; then
  echo "=== Layer 3: Real Full-Agent E2E Closed Loop (CuTestTarget, harness=$HARNESS_MODE) ==="
  stage_isolated_runtime
  CYPHER_CU_E2E_HARNESS="$HARNESS_MODE" \
    run_layer "$CARGO" test --locked --no-default-features -p cypher-engine --test it \
    computer_use_live::layer3_real_llm_desktop_run_closed_loop \
    -- --ignored --nocapture --test-threads=1
fi

echo "=== Computer Use gates finished; see per-harness PASS/SKIP above ==="
