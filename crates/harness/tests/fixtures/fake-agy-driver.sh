#!/bin/sh
# A scripted Antigravity driver for crates/harness/tests/it/agy.rs: speaks the
# wire of protocol/vectors/agy-acp-v1.json (agent-events-v1.json plus the
# additions of docs/design/antigravity.md §4) without Node or agy.
# argv: <log file> <lines file>. Every stdin line is appended to the log.
# A run's scenario is the word after "scenario:" in its first `send`; a probe
# answers its one control frame.
LOG="$1"
LINES="$2"

out() { printf '%s\n' "$1"; }
next() {
  IFS= read -r LINE || exit 0
  printf '%s\n' "$LINE" >>"$LOG"
}
park() {
  while IFS= read -r LINE; do
    printf '%s\n' "$LINE" >>"$LOG"
    case "$LINE" in
      *'"type":"close"'*) exit 0 ;;
      *'"type":"send"'*)
        case "$LINE" in
          *settle-bg*)
            out '{"type":"backgroundActivity","active":false}'
            out '{"type":"event","event":{"type":"textDelta","text":"settled"}}'
            out '{"type":"event","event":{"type":"done","status":"completed","result":"settled","error":null,"sessionId":"a9e1c2d3-0001-4000-8000-000000000001"}}' ;;
          *)
            out '{"type":"event","event":{"type":"textDelta","text":"next turn"}}'
            out '{"type":"event","event":{"type":"done","status":"completed","result":"next turn","error":null,"sessionId":"a9e1c2d3-0001-4000-8000-000000000001"}}' ;;
        esac ;;
    esac
  done
  exit 0
}

out '{"type":"ready","wire":{"major":1,"minor":1},"driver":"0.1.0-fake","runtime":"agy","agy":"1.5.25","acp":1}'
next
case "$LINE" in
  *'"type":"listModels"'*)
    case "$LINE" in *signed-out*) SIGNED_OUT=1 ;; esac
    if [ -n "$SIGNED_OUT" ]; then
      out '{"type":"auth","state":"signedOut","methods":["oauth-personal","oauth-business","gemini-api-key","agent-platform"]}'
    else
      out '{"type":"agyModels","models":[{"id":"gemini-4-hydrogen","name":"Gemini 4 Hydrogen","levels":["low","medium","high","xhigh"]}],"current":{"model":"gemini-4-hydrogen","level":"low"},"tier":"free-tier"}'
    fi
    next; exit 0 ;;
  *'"type":"signIn"'*)
    out '{"type":"auth","state":"signedIn","methods":["oauth-personal"]}'
    next; exit 0 ;;
  *'"type":"signOut"'*)
    out '{"type":"auth","state":"signedOut","methods":["oauth-personal"]}'
    next; exit 0 ;;
esac
next # the first send
case "$LINE" in
  *scenario:replay*)
    cat "$LINES"
    park ;;
  *scenario:signedout*)
    out '{"type":"auth","state":"signedOut","methods":["oauth-personal"]}'
    park ;;
  *scenario:plugin*)
    out '{"type":"plugin","state":"stale","want":"0.2.0"}'
    park ;;
  *scenario:bg-outbox*)
    out '{"type":"backgroundActivity","active":true}'
    out '{"type":"event","event":{"type":"done","status":"completed","result":"bg started","error":null,"sessionId":"a9e1c2d3-0001-4000-8000-000000000001"}}'
    park ;;
  *scenario:bg-crash*)
    out '{"type":"backgroundActivity","active":true}'
    out '{"type":"event","event":{"type":"textDelta","text":"partial"}}'
    printf 'agy exited: bg boom\n' >&2
    exit 3 ;;
  *scenario:crash*)
    out '{"type":"event","event":{"type":"textDelta","text":"partial"}}'
    printf 'agy exited: boom\n' >&2
    exit 3 ;;
  *)
    out '{"type":"event","event":{"type":"done","status":"completed","result":null,"error":null,"sessionId":null}}'
    park ;;
esac
