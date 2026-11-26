#!/bin/bash
# Run one experiment: ./run.sh experiments/e1-streaming.ts [args...]
# Needs network + Keychain (the real Claude subscription OAuth), so run outside any sandbox.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.local/node-v24.19.0/bin:$PATH"
mkdir -p "$HOME/.cypher-development/runtime-redesign/work"
exec node "$@"
