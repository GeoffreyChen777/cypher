#!/bin/sh
# Cypher's PreToolUse gate (docs/design/antigravity.md §Q2). Inert unless Cypher's agy driver
# started this agy (the env is inherited by the hook): `allow` = no opinion, agy's own policy.
if [ -z "$CYPHER_AGY_SOCKET" ]; then cat >/dev/null; printf '{"decision":"allow"}'; exit 0; fi
# Inside Cypher every failure is a deny: the bridge prints one itself on any socket or parse
# error; a bridge that cannot start, dies or prints nothing gets this script's deny.
out=$("$CYPHER_AGY_NODE" "$CYPHER_AGY_HOOK" 2>/dev/null)
case "$out" in
  '{"decision":"auto_approve"'*|'{"decision":"deny"'*|'{"decision":"force_ask"'*|'{"decision":"allow"}') printf '%s' "$out" ;;
  *) printf '{"decision":"deny","reason":"Cypher policy: the permission bridge did not answer."}' ;;
esac
exit 0
