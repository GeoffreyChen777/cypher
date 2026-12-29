#!/bin/sh
# A scripted Claude runtime driver for crates/harness/tests/it/claude.rs: speaks
# the wire of protocol/vectors/agent-events-v1.json without Node or the SDK.
# argv: <log file> [wire major]. Every stdin line is appended to the log.
# The scenario is the word after "scenario:" in the first `send`'s text.
LOG="$1"
MAJOR="${2:-1}"
SID="81bc497e-db7e-4a5b-bfe1-abc3b5f2ff50"

out() { printf '%s\n' "$1"; }
ev() { printf '{"type":"event","event":%s}\n' "$1"; }
next() {
  IFS= read -r LINE || exit 0
  printf '%s\n' "$LINE" >>"$LOG"
}
started() {
  ev '{"type":"sessionStarted","harness":"claude-code","model":"claude-haiku-5-5","tools":["Read","bash"],"cwd":"/tmp","sessionId":"'"$1"'","assistantMessageId":"m-1"}'
}
done_ok() {
  ev '{"type":"done","status":"completed","result":"'"$1"'","error":null,"sessionId":"'"$SID"'"}'
}
# Parked: answer later sends with one more turn each, exit on close.
park() {
  while IFS= read -r LINE; do
    printf '%s\n' "$LINE" >>"$LOG"
    case "$LINE" in
      *'"type":"close"'*) exit 0 ;;
      *'"type":"send"'*)
        ev '{"type":"steered","assistantMessageId":"m-2","nextAssistantMessageId":"m-3"}'
        ev '{"type":"textDelta","text":"next turn"}'
        done_ok "next turn" ;;
    esac
  done
  exit 0
}

out '{"type":"ready","wire":{"major":'"$MAJOR"',"minor":3},"driver":"0.0.0-fake","sdk":"fake","cli":"fake"}'
next # start
next # first send
case "$LINE" in
  *scenario:stream*)
    out '{"type":"futureFrame","x":1}'
    started "$SID"
    out '{"type":"event","event":{"type":"availableCommands","commands":[{"name":"compact","description":""}]}}'
    ev '{"type":"reasoningDelta","text":"thinking"}'
    ev '{"type":"textDelta","text":"Hello"}'
    out 'this is not json'
    ev '{"type":"textDelta","text":" world"}'
    ev '{"type":"assistantMessageCompleted","assistantMessageId":"m-1","model":{"model":"claude-haiku-5-5"}}'
    ev '{"type":"usage","inputTokens":18512,"outputTokens":40}'
    done_ok "Hello world"
    park ;;
  *scenario:tool*)
    started "$SID"
    ev '{"type":"toolCall","id":"toolu_1","call":{"kind":"exec","command":"cargo test"}}'
    ev '{"type":"toolProgress","id":"toolu_1","output":"running 1"}'
    ev '{"type":"toolProgress","id":"toolu_1","output":"running 1\ntest a ... ok"}'
    ev '{"type":"toolResult","id":"toolu_1","isError":false,"output":"'"$(head -c 20000 /dev/zero | tr '\0' x)"'"}'
    ev '{"type":"toolProgress","id":"toolu_1","output":"late"}'
    done_ok "ran"
    park ;;
  *scenario:ask*)
    started "$SID"
    ev '{"type":"toolCall","id":"toolu_push","call":{"kind":"exec","command":"git push"}}'
    out '{"type":"policyAsk","requestId":"ask-3","toolUseId":"toolu_push","questions":[{"id":"ask-3","header":"Run outside the sandbox?","question":"git push","options":["Allow once","Deny"],"multiSelect":false}]}'
    next # the answer
    case "$LINE" in
      *'"Allow once"'*) ev '{"type":"toolResult","id":"toolu_push","isError":false,"output":"pushed","permission":{"outcome":"outside","scope":"once"}}' ;;
      *) ev '{"type":"toolResult","id":"toolu_push","isError":true,"output":"denied"}' ;;
    esac
    done_ok "asked"
    park ;;
  *scenario:withdraw*)
    started "$SID"
    out '{"type":"policyAsk","requestId":"ask-9","toolUseId":null,"questions":[{"id":"ask-9","header":"Which?","question":"Which?","options":["A","B"],"multiSelect":false}]}'
    sleep 0.3
    out '{"type":"askWithdrawn","requestId":"ask-9"}'
    sleep 0.3
    done_ok "withdrawn"
    park ;;
  *scenario:steer*)
    started "$SID"
    ev '{"type":"textDelta","text":"before"}'
    next # the steer
    case "$LINE" in
      *'"type":"send"'*'"uuid":"steer-1"'*|*'"uuid":"steer-1"'*'"type":"send"'*)
        ev '{"type":"steered","assistantMessageId":"m-1","nextAssistantMessageId":"m-2"}'
        ev '{"type":"textDelta","text":"after"}' ;;
    esac
    done_ok "steered"
    park ;;
  *scenario:interrupt*)
    started "$SID"
    ev '{"type":"textDelta","text":"working"}'
    next # the interrupt
    case "$LINE" in
      *'"type":"interrupt"'*) ev '{"type":"done","status":"interrupted","result":null,"error":null,"sessionId":"'"$SID"'"}' ;;
    esac
    park ;;
  *scenario:deaf*)
    # Ignores interrupt and close alike: Rust must signal the group.
    started "$SID"
    trap '' TERM
    while IFS= read -r LINE; do printf '%s\n' "$LINE" >>"$LOG"; done
    sleep 30 ;;
  *scenario:crash*)
    started "crashed-session"
    ev '{"type":"textDelta","text":"partial"}'
    echo "driver: something broke" >&2
    exit 3 ;;
  *scenario:command*)
    # A turn the driver answers itself (`/fast` before Claude Code started a
    # session): no sessionStarted, a Done without a session id.
    ev '{"type":"textDelta","text":"Fast mode disabled."}'
    ev '{"type":"done","status":"completed","result":"Fast mode disabled.","error":null,"sessionId":null}'
    park ;;
  *scenario:translate*)
    # Translation's side-band events (agent-events-v1.json `sideBand`).
    started "$SID"
    ev '{"type":"inputTranslation","source":"请解释","text":"Please explain"}'
    ev '{"type":"textDelta","text":"All done."}'
    ev '{"type":"translation","text":"All done.\n\n---\n\n全部完成。"}'
    ev '{"type":"translation","text":"Let me look.\n\n---\n\n我看看。","source":"Let me look."}'
    done_ok "All done."
    park ;;
  *scenario:resume*)
    started "$SID"
    done_ok "resumed"
    park ;;
  *scenario:stray*)
    # A `bash` group the driver records and never reaps.
    perl -e 'setpgrp(0, 0); exec @ARGV' sleep 300 </dev/null >/dev/null 2>&1 &
    STRAY=$!
    printf '{"op":"spawn","pgid":%s,"pid":%s,"startMs":%s000,"toolUseId":"toolu_bash","chatId":"chat-stray"}\n' "$STRAY" "$STRAY" "$(date +%s)" >>"$CYPHER_CLAUDE_PID_FILE"
    printf '%s\n' "$STRAY" >"$LOG.stray"
    started "$SID"
    done_ok "spawned"
    # Exits on close without killing it.
    park ;;
  *)
    started "$SID"
    done_ok "ok"
    park ;;
esac
