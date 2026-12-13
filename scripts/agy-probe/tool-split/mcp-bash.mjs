// Tiny stdio MCP server offering a Pi-like `bash` tool (probe only).
import { spawn } from "node:child_process"; import fs from "node:fs"; import readline from "node:readline";
const LOG = process.env.CYPROBE_MCP_LOG || "/dev/null";
const log = (o) => fs.appendFileSync(LOG, JSON.stringify({ t: Date.now(), ...o }) + "\n");
const out = (m) => process.stdout.write(JSON.stringify(m) + "\n");
const BASH = { name: "bash", description: "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.",
  inputSchema: { type: "object", required: ["command"], properties: { command: { type: "string", description: "Shell command to execute" }, timeout: { type: "number", description: "Timeout in seconds (optional, no default timeout)" } } } };
function run(command, timeout) { return new Promise((res) => {
  const t0 = Date.now(); let buf = "";
  const ch = spawn("/bin/bash", ["-c", command], { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  ch.stdout.on("data", (d) => buf += d); ch.stderr.on("data", (d) => buf += d);
  const timer = setTimeout(() => { try { ch.kill("SIGKILL"); } catch {} }, (timeout || 60) * 1000);
  // resolve on the shell's exit, not on pipe close: a backgrounded child may keep the pipes open
  ch.on("exit", (code, sig) => { clearTimeout(timer); setTimeout(() => res({ output: buf.slice(-50000), exit_code: code ?? -1, signal: sig, wall_time_seconds: (Date.now() - t0) / 1000 }), 150); });
}); }
log({ ev: "start", cwd: process.cwd(), argv: process.argv.slice(2) });
readline.createInterface({ input: process.stdin }).on("line", async (line) => {
  let m; try { m = JSON.parse(line); } catch { return; }
  log({ ev: "in", m });
  if (m.method === "initialize") out({ jsonrpc: "2.0", id: m.id, result: { protocolVersion: m.params?.protocolVersion || "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "cyprobe", version: "0.0.1" } } });
  else if (m.method === "tools/list") out({ jsonrpc: "2.0", id: m.id, result: { tools: [BASH] } });
  else if (m.method === "tools/call") {
    const a = m.params?.arguments || {};
    if (m.params?.name !== "bash" || typeof a.command !== "string") return out({ jsonrpc: "2.0", id: m.id, result: { isError: true, content: [{ type: "text", text: "unknown tool or missing command" }] } });
    const r = await run(a.command, a.timeout); log({ ev: "ran", command: a.command, r });
    out({ jsonrpc: "2.0", id: m.id, result: { content: [{ type: "text", text: r.output + (r.exit_code ? "\n[exit code " + r.exit_code + "]" : "") }], isError: r.exit_code !== 0 } });
  } else if (m.id !== undefined && m.method) out({ jsonrpc: "2.0", id: m.id, result: {} });
});
