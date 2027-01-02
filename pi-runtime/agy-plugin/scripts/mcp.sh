#!/bin/sh
# Cypher's MCP bridge for Antigravity chats (timeoutSeconds: -1 in mcp_config.json lifts agy's
# 3-minute MCP tool-call cap). Inert unless Cypher's agy driver started this agy (the env is
# inherited by the plugin MCP server): in the user's own agy sessions it speaks minimal MCP and
# exposes an empty tool list without starting Node or polluting the session.
if [ -n "$CYPHER_AGY_SOCKET" ]; then
  exec "$CYPHER_AGY_NODE" "$CYPHER_AGY_MCP_BRIDGE"
fi

# Inert mode: zero-dependency minimal stdio MCP responder (tools: []).
exec awk '
{
  line = $0
  sub(/\r$/, "", line)
  if (line == "") next

  # Extract JSON-RPC id (number or quoted string); notifications have no id.
  id = ""
  if (match(line, /"id"[ \t]*:[ \t]*("[^"]*"|-?[0-9]+)/)) {
    pair = substr(line, RSTART, RLENGTH)
    sub(/^"id"[ \t]*:[ \t]*/, "", pair)
    id = pair
  }
  if (id == "" || id == "null") next

  # Extract JSON-RPC method string.
  method = ""
  if (match(line, /"method"[ \t]*:[ \t]*"[^"]*"/)) {
    mpair = substr(line, RSTART, RLENGTH)
    sub(/^"method"[ \t]*:[ \t]*"/, "", mpair)
    sub(/"$/, "", mpair)
    method = mpair
  }

  if (method == "initialize") {
    proto = "2025-06-18"
    if (match(line, /"protocolVersion"[ \t]*:[ \t]*"[^"]*"/)) {
      ppair = substr(line, RSTART, RLENGTH)
      sub(/^"protocolVersion"[ \t]*:[ \t]*"/, "", ppair)
      sub(/"$/, "", ppair)
      if (ppair != "") proto = ppair
    }
    printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":\"%s\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"cypher\",\"version\":\"1.0.3\"}}}\n", id, proto
    fflush()
  } else if (method == "tools/list") {
    printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"tools\":[]}}\n", id
    fflush()
  } else if (method == "ping") {
    printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\n", id
    fflush()
  } else {
    printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}\n", id
    fflush()
  }
}
'
