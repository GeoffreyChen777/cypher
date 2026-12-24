#!/usr/bin/env python3
"""Fake multiplexed Pi worker for cypher-harness & cypher-engine tests.

Speaks the framed JSONL protocol of `pi-runtime/pi-worker.mjs` with zero
external dependencies so pool lifecycle, cap spill, crash containment,
recycling, idle auto-stop, live level updates, backgroundActivity, and
Layer 1 park->evict->resume can be tested deterministically.
"""
import json
import os
import sys
import threading
import time

write_lock = threading.Lock()
state_lock = threading.Lock()
sessions = {}
completed_sessions = 0
log_path = os.environ.get("FAKE_WORKER_LOG")
base_rss = int(os.environ.get("FAKE_RSS_BYTES", str(32 * 1024 * 1024)))
close_rss = int(os.environ.get("FAKE_RSS_ON_CLOSE", str(base_rss)))
open_delay_ms = int(os.environ.get("FAKE_OPEN_DELAY_MS", "0"))


def emit(frame):
    line = json.dumps(frame, separators=(",", ":")) + "\n"
    with write_lock:
        sys.stdout.write(line)
        sys.stdout.flush()


def audit(entry):
    if not log_path:
        return
    entry = {**entry, "pid": os.getpid()}
    with write_lock:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry, separators=(",", ":")) + "\n")


def emit_rpc(session_key, payload):
    emit({"type": "rpc", "sessionKey": session_key, "payload": payload})


def emit_text_turn(session_key, text):
    emit_rpc(session_key, {"type": "agent_start"})
    emit_rpc(session_key, {"type": "message_start", "message": {"role": "assistant"}})
    emit_rpc(
        session_key,
        {
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_delta", "delta": text},
        },
    )
    emit_rpc(
        session_key,
        {
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "gpt-5",
                "stopReason": "stop",
                "content": [{"type": "text", "text": text}],
            },
        },
    )
    emit_rpc(session_key, {"type": "agent_settled"})


def run_prompt_worker(session_key, message, cancel_ev):
    with state_lock:
        sess = sessions.get(session_key)
        if not sess:
            return
        level = sess["level"]
        chat_id = sess["chatId"]

    audit({"event": "prompt", "sessionKey": session_key, "chatId": chat_id, "message": message})

    if message == "bg_on":
        emit({"type": "backgroundActivity", "sessionKey": session_key, "active": True})
        emit_text_turn(session_key, f"bg-on:pid={os.getpid()}")
        return
    if message == "bg_off":
        emit({"type": "backgroundActivity", "sessionKey": session_key, "active": False})
        emit_text_turn(session_key, f"bg-off:pid={os.getpid()}")
        return
    if message == "report_level":
        emit_text_turn(session_key, f"level={level}:pid={os.getpid()}")
        return
    if message == "hold":
        emit_rpc(session_key, {"type": "agent_start"})
        cancel_ev.wait(timeout=60)
        if cancel_ev.is_set():
            emit_rpc(
                session_key,
                {
                    "type": "message_end",
                    "message": {"role": "assistant", "stopReason": "aborted", "content": []},
                },
            )
            emit_rpc(session_key, {"type": "agent_settled"})
        return
    if message == "ignore_abort":
        emit_rpc(session_key, {"type": "agent_start"})
        # Intentionally ignore abort to verify interrupt escalation closes only this session.
        time.sleep(60)
        return
    if message.startswith("slow:"):
        ms = int(message.split(":", 1)[1])
        emit_rpc(session_key, {"type": "agent_start"})
        if cancel_ev.wait(timeout=ms / 1000.0):
            emit_rpc(
                session_key,
                {
                    "type": "message_end",
                    "message": {"role": "assistant", "stopReason": "aborted", "content": []},
                },
            )
            emit_rpc(session_key, {"type": "agent_settled"})
            return
        emit_text_turn(session_key, f"slow-done:pid={os.getpid()}:key={session_key}")
        return

    emit_text_turn(session_key, f"reply:{message}:pid={os.getpid()}:key={session_key}")


def handle_open(frame):
    req_id = frame.get("requestId")
    key = frame.get("sessionKey", "")
    if open_delay_ms > 0:
        time.sleep(open_delay_ms / 1000.0)
    session_dir = frame.get("sessionDir") or "/tmp"
    os.makedirs(session_dir, exist_ok=True)
    session_file = os.path.join(session_dir, f"{key}-{os.getpid()}.jsonl")
    with open(session_file, "a", encoding="utf-8"):
        pass
    env = frame.get("env") or {}
    chat_id = env.get("CYPHER_CHAT_ID", "")
    level = env.get("CYPHER_PERMISSION_LEVEL", "workspace-write")
    with state_lock:
        sessions[key] = {
            "sessionFile": session_file,
            "cwd": frame.get("cwd", ""),
            "chatId": chat_id,
            "level": level,
            "cancel": threading.Event(),
        }
    audit({"event": "open", "sessionKey": key, "chatId": chat_id, "cwd": frame.get("cwd", ""), "level": level})
    emit({"type": "open_result", "requestId": req_id, "sessionKey": key, "ok": True, "rssBytes": base_rss})


def handle_rpc(frame):
    key = frame.get("sessionKey", "")
    payload = frame.get("payload") or {}
    cmd_id = payload.get("id")
    cmd_type = payload.get("type", "")
    with state_lock:
        sess = sessions.get(key)
    if not sess:
        emit_rpc(
            key,
            {"id": cmd_id, "type": "response", "command": cmd_type, "success": False, "error": f"Session not open: {key}"},
        )
        return

    if cmd_type == "get_state":
        emit_rpc(
            key,
            {
                "id": cmd_id,
                "type": "response",
                "command": "get_state",
                "success": True,
                "data": {
                    "sessionFile": sess["sessionFile"],
                    "model": {"provider": "openai", "id": "gpt-5", "name": "GPT-5"},
                    "thinkingLevel": "medium",
                    "isStreaming": False,
                    "isCompacting": False,
                },
            },
        )
    elif cmd_type == "switch_session":
        path = payload.get("sessionPath", "")
        with state_lock:
            sess["sessionFile"] = path
        audit({"event": "switch_session", "sessionKey": key, "chatId": sess["chatId"], "sessionPath": path})
        emit_rpc(key, {"id": cmd_id, "type": "response", "command": "switch_session", "success": True, "data": {"cancelled": False}})
    elif cmd_type in ("set_model", "set_thinking_level", "get_session_stats"):
        emit_rpc(key, {"id": cmd_id, "type": "response", "command": cmd_type, "success": True, "data": {}})
    elif cmd_type == "abort":
        sess["cancel"].set()
        emit_rpc(key, {"id": cmd_id, "type": "response", "command": "abort", "success": True})
    elif cmd_type == "prompt":
        msg = payload.get("message", "")
        cancel_ev = threading.Event()
        with state_lock:
            sess["cancel"] = cancel_ev
        emit_rpc(
            key,
            {
                "id": cmd_id,
                "type": "response",
                "command": "prompt",
                "success": True,
                "data": {"disposition": "started"},
            },
        )
        t = threading.Thread(target=run_prompt_worker, args=(key, msg, cancel_ev), daemon=True)
        t.start()
    else:
        emit_rpc(
            key,
            {"id": cmd_id, "type": "response", "command": cmd_type, "success": False, "error": f"Unknown command: {cmd_type}"},
        )


def handle_close(frame):
    global completed_sessions
    req_id = frame.get("requestId")
    key = frame.get("sessionKey", "")
    with state_lock:
        sess = sessions.pop(key, None)
        if sess is not None:
            completed_sessions += 1
        open_count = len(sessions)
        done_count = completed_sessions
    if sess is not None:
        audit({"event": "close", "sessionKey": key, "chatId": sess["chatId"]})
    emit(
        {
            "type": "closed",
            "requestId": req_id,
            "sessionKey": key,
            "rssBytes": close_rss,
            "openSessions": open_count,
            "completedSessions": done_count,
        }
    )


def main():
    emit({"type": "ready", "protocol": 1, "pid": os.getpid(), "rssBytes": base_rss})
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            frame = json.loads(line)
        except Exception as err:
            emit({"type": "error", "requestId": None, "sessionKey": None, "error": str(err)})
            continue
        ftype = frame.get("type")
        if ftype == "open":
            threading.Thread(target=handle_open, args=(frame,), daemon=True).start()
        elif ftype == "rpc":
            handle_rpc(frame)
        elif ftype == "level":
            key = frame.get("sessionKey", "")
            lvl = frame.get("level", "")
            with state_lock:
                sess = sessions.get(key)
                if sess:
                    sess["level"] = lvl
                    audit({"event": "level", "sessionKey": key, "chatId": sess["chatId"], "level": lvl})
        elif ftype == "close":
            handle_close(frame)
        elif ftype == "stats":
            with state_lock:
                emit(
                    {
                        "type": "stats",
                        "requestId": frame.get("requestId"),
                        "pid": os.getpid(),
                        "rssBytes": base_rss,
                        "openSessions": len(sessions),
                        "completedSessions": completed_sessions,
                        "sessions": list(sessions.keys()),
                    }
                )
        elif ftype == "shutdown":
            audit({"event": "shutdown"})
            sys.exit(0)


if __name__ == "__main__":
    main()
