# shellcheck shell=bash
# Shared by the check, desktop and simulator entry points. No global cargo
# configuration: explicit caller locations, CI and non-opted-in Macs win.
cypher_cache_enabled() {
  [[ -z "${CI:-}" && -z "${GITHUB_ACTIONS:-}" ]] || return 1
  case "${CYPHER_BUILD_CACHE:-auto}" in
    0) return 1 ;;
    1) ;;
    auto) [[ "${OSTYPE:-}" == darwin* && -f "$HOME/Library/Application Support/CypherBuild/config.json" ]] || return 1 ;;
    *) echo "CYPHER_BUILD_CACHE: use auto, 1 or 0" >&2; exit 2 ;;
  esac
  case "$1" in
    ios) [[ -z "${IOS_TEST_DERIVED_DATA:-}${CYPHER_SPM_CACHE:-}" ]] ;;
    rust) [[ -z "${CARGO_TARGET_DIR:-}${CARGO_BUILD_TARGET_DIR:-}${CARGO_BUILD_BUILD_DIR:-}" ]] ;;
    *) return 2 ;;
  esac
}

# Paired instances keep their checkout identity even though their working
# directory and executable now live outside the checkout.
cypher_snapshot_owned() {
  [[ -f "$1/bin/build.json" && -x "$1/bin/cypher" ]] || return 1
  python3 - "$1" <<'PY'
import json
from pathlib import Path
import sys
root = Path(sys.argv[1])
binary = root / 'bin/cypher'
owned = (binary.resolve() == binary and
         json.loads((root / 'bin/build.json').read_text())['checkout'] == str(Path.cwd()))
sys.exit(0 if owned else 1)
PY
}
