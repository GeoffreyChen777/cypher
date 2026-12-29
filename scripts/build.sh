#!/usr/bin/env bash
# One entry point per workflow. Only launch starts an app.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=ci/cache-env.sh
source scripts/ci/cache-env.sh
action="${1:-}"
if [[ $# -gt 0 ]]; then shift; fi
case "$action" in
  dev|launch)
    if cypher_cache_enabled rust; then
      exec python3 scripts/ci/dev_snapshot.py "$action" "$@"
    fi
    if [[ "$action" == launch || $# -gt 0 ]]; then
      echo 'Isolated snapshots require the local cache (CYPHER_BUILD_CACHE=1) and no target override.' >&2
      exit 2
    fi
    exec cargo build --locked -p cypher --features development ;;
  test) exec bash scripts/check.sh rust-test "$@" ;;
  check)
    if [[ $# -eq 0 ]]; then set -- all; fi
    exec bash scripts/check.sh "$@" ;;
  ios) exec bash scripts/check.sh ios ;;
  cargo)
    if cypher_cache_enabled rust; then
      case "${1:-}" in
        check|test|clippy|build)
          exec python3 scripts/ci/build_cache.py run verify "${CARGO:-cargo}" "$@" ;;
        *) echo 'Managed cargo supports build, test, check and clippy only.' >&2; exit 2 ;;
      esac
    fi
    exec "${CARGO:-cargo}" "$@" ;;
  *) echo 'Usage: scripts/build.sh dev [NAME] | launch NAME | test | check [STAGE...] | ios | cargo COMMAND ...' >&2; exit 2 ;;
esac
