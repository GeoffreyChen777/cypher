#!/usr/bin/env bash
# status | gc [--dry-run] | install | uninstall
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
  install|uninstall) exec python3 scripts/ci/cache_service.py "$@" ;;
  status|gc) exec python3 scripts/ci/build_cache.py "$@" ;;
  *) echo 'Usage: scripts/cache.sh status | gc [--dry-run] | install | uninstall' >&2; exit 2 ;;
esac
