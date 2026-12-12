// Cypher's MCP server for Antigravity (docs/design/antigravity.md §2): a stdio MCP server agy
// spawns from session/new's `mcpServers` (name `cypher`), proxying tools/list and tools/call to
// the chat's driver socket ($CYPHER_AGY_SOCKET), so Cypher's tools run in the driver, under the
// same policy and tool module as on Pi and Claude (runtimes.md §6.1). No dependencies.
import { connect } from "node:net";

const path = process.env.CYPHER_AGY_SOCKET;
let socket;
let seq = 0;
const waiting = new Map();
let socketBuffer = "";

function driver(message) {
  return new Promise((resolve, reject) => {
    if (!path) return reject(new Error("Cypher's driver socket is not set."));
    if (!socket) {
      socket = connect(path);
      socket.setEncoding("utf8");
      socket.on("data", (chunk) => {
        socketBuffer += chunk;
        let at;
        while ((at = socketBuffer.indexOf("\n")) >= 0) {
          const line = socketBuffer.slice(0, at);
          socketBuffer = socketBuffer.slice(at + 1);
          let reply;
          try {
            reply = JSON.parse(line);
          } catch {
            continue;
          }
          const pending = waiting.get(reply.id);
          if (!pending) continue;
          waiting.delete(reply.id);
          if (reply.error) pending.reject(new Error(reply.error));
          else pending.resolve(reply);
        }
      });
      const fail = (error) => {
        for (const pending of waiting.values()) pending.reject(error instanceof Error ? error : new Error("Cypher's driver closed the connection."));
        waiting.clear();
        socket = undefined;
      };
      socket.on("error", fail);
      socket.on("close", fail);
    }
    const id = ++seq;
    waiting.set(id, { resolve, reject });
    socket.write(`${JSON.stringify({ ...message, id })}\n`);
  });
}

const write = (frame) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...frame })}\n`);
// agy went away (it gave up on a call and closed our pipes): a late reply has no reader; just end.
process.stdout.on("error", () => process.exit(0));

async function handle(frame) {
  switch (frame.method) {
    case "initialize":
      return { protocolVersion: frame.params?.protocolVersion ?? "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "cypher", version: "1.0.0" } };
    case "ping":
      return {};
    case "tools/list":
      return { tools: (await driver({ type: "tools/list" })).tools };
    case "tools/call": {
      try {
        // `callId`: the MCP request id, which agy's notifications/cancelled names.
        return (await driver({ type: "tools/call", callId: frame.id, name: frame.params?.name, arguments: frame.params?.arguments ?? {} })).result;
      } catch (error) {
        return { content: [{ type: "text", text: `Cypher's tool failed: ${error.message}` }], isError: true };
      }
    }
    default: {
      const error = new Error(`Method not found: ${frame.method}`);
      error.code = -32601;
      throw error;
    }
  }
}

let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let at;
  while ((at = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, at).trim();
    buffer = buffer.slice(at + 1);
    if (!line) continue;
    let frame;
    try {
      frame = JSON.parse(line);
    } catch {
      continue;
    }
    if (frame.id === undefined || frame.id === null) {
      // agy gave up on a call (e.g. its 3-minute MCP cut): the driver abandons it (a sync subagent's child is cancelled).
      if (frame.method === "notifications/cancelled" && frame.params?.requestId !== undefined) driver({ type: "cancel", callId: frame.params.requestId }).catch(() => {});
      continue; // other notifications (initialized)
    }
    handle(frame).then(
      (result) => write({ id: frame.id, result }),
      (error) => write({ id: frame.id, error: { code: error.code ?? -32603, message: error.message } }),
    );
  }
});
process.stdin.on("end", () => process.exit(0));
