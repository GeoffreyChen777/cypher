#!/usr/bin/env python3
"""Seed one mock chat whose runs show the tool catalogue's names: every kind of
tool a transcript can show (typed kinds, Cypher's MCP tools, Claude and agy
built-ins, an owner MCP tool, `mcp_cypher_*` and an unknown snake_case name),
in two tool groups so their summary lines show too.

    docs/development/tool-catalogue/seed-tools.py <engine-data-dir> <project-dir> <rules-file>

The engine must run the mock harness with CYPHER_MOCK_RULES=<rules-file>
(crates/harness/src/mock/script.rs); needs target/debug/examples/rpc_probe
(cargo build -p cypher-rpc --example rpc_probe).
"""

import json
import os
import subprocess
import sys
import time
import uuid

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PROBE = os.path.join(ROOT, "target", "debug", "examples", "rpc_probe")
if len(sys.argv) != 4:
    sys.exit(__doc__)
ENGINE_DIR, PROJECT, RULES = (os.path.abspath(os.path.expanduser(a)) for a in sys.argv[1:])


def call(method, params):
    out = subprocess.run([PROBE, ENGINE_DIR, method, json.dumps(params)], capture_output=True, text=True)
    if out.returncode != 0:
        sys.exit(f"{method} failed: {out.stderr.strip()}")
    try:
        return json.loads(out.stdout.strip())
    except ValueError:
        return out.stdout.strip()


def mutate(op, **fields):
    return call("Mutate", {"op": op, **fields})


n = 0


def tool(call_json, output="ok"):
    global n
    n += 1
    return {"tool": {"id": f"t{n}", "call": call_json, "output": output}}


def unknown(name, **input):
    return tool({"kind": "unknown", "name": name, "input": input or None})


FIRST = [
    {"text": "Looking around first."},
    tool({"kind": "exec", "command": "cargo test -p cypher-proto"}),
    tool({"kind": "readFile", "path": "crates/proto/src/view/tool_chips.rs"}),
    tool({"kind": "editFile", "path": "crates/proto/src/view/tool_chips.rs"}),
    tool({"kind": "writeFile", "path": "protocol/vectors/tool-display-v1.json"}),
    tool({"kind": "glob", "pattern": "**/*.swift"}),
    tool({"kind": "webSearch", "query": "SF Symbols server rack"}),
    tool({"kind": "webFetch", "url": "https://developer.apple.com/sf-symbols/"}),
    tool({"kind": "todo", "items": [{"text": "inventory", "done": True}, {"text": "vector", "done": False}]}),
    tool({"kind": "mcp", "server": "github", "tool": "create_issue"}),
    unknown("codemode", code="await tools.read({ path: 'a' }); await tools.bash({ command: 'ls' });"),
    unknown("tool_search", query="linear issues"),
    unknown("subagent", agent="planner", task="Plan the catalogue"),
    unknown("memory", command="view", path="/project/MEMORY.md"),
    unknown("search_history", query="tool chips"),
    {"text": "Now the Antigravity and Claude names."},
    unknown("update_focus"),
    unknown("generate_image"),
    unknown("search_web"),
    unknown("edit_file"),
    unknown("read_url_content"),
    unknown("ask_question"),
    unknown("request_permission"),
    unknown("goal_complete"),
    unknown("send_message"),
    unknown("Artifact"),
    unknown("ArtifactComments"),
    unknown("list_resources"),
    unknown("finish"),
    unknown("mcp_cypher_brand_new_thing"),
    unknown("mcp__linear__list_issues"),
    unknown("some_custom_tool_v2"),
    {"text": "Every tool above is named by the catalogue; none shows its raw name."},
]

with open(RULES, "w") as out:
    json.dump([{"match": ["Show every tool kind"], "script": FIRST}], out, indent=1)

device = call("EngineInfo", {})["deviceId"]
os.makedirs(PROJECT, exist_ok=True)
space = str(uuid.uuid4())
mutate("createSpace", spaceId=space, deviceId=device, path=PROJECT, name="tool-catalogue", gitDetected=False)
chat = str(uuid.uuid4())
mock = {"harness": "mock", "model": None, "reasoning": None, "modelOptions": {}, "sandbox": "workspace-write"}
mutate("createChat", chatId=chat, spaceId=space, config=mock)
mutate("renameChat", chatId=chat, title="Tool catalogue")
call(
    "QueueCommand",
    {
        "chatId": chat,
        "command": {
            "kind": "run",
            "request": {
                "prompt": "Show every tool kind the transcript can name.",
                "harness": "mock",
                "model": None,
                "reasoning": None,
                "cwd": PROJECT,
                "sandbox": "workspace-write",
                "resume": None,
            },
            "messageId": str(uuid.uuid4()),
        },
    },
)
time.sleep(5)
print(chat)
