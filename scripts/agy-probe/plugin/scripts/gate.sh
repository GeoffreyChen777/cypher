#!/bin/sh
# Inert unless Cypher started this agy: no env, no decision change.
if [ -z "$CYPHER_PROBE_HOOK" ]; then cat >/dev/null; printf '{"decision":"allow"}'; exit 0; fi
exec "$CYPHER_PROBE_NODE" "$CYPHER_PROBE_HOOK"
