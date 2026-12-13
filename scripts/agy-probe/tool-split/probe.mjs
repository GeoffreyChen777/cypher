// agy tool-split probe: runs several ACP sessions against the owner's unmodified `agy acp`
// and records every frame. Usage: node probe.mjs <probe dir> [only-run-name,...]
import { spawn, spawnSync } from "node:child_process"; import fs from "node:fs"; import readline from "node:readline"; import path from "node:path";
const P = process.argv[2]; const only = process.argv[3] ? process.argv[3].split(",") : null;
const OUT = P + "/out"; fs.mkdirSync(OUT, { recursive: true });
const baseEnv = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(CYPHER|PI)_/.test(k)));
const note = (o) => { fs.appendFileSync(OUT + "/probe.jsonl", JSON.stringify({ t: new Date().toISOString(), ...o }) + "\n"); console.log(JSON.stringify(o).slice(0, 400)); };
const agyCmd = (args) => { const r = spawnSync("agy", args, { env: baseEnv, encoding: "utf8", timeout: 60000 }); note({ cmd: "agy " + args.join(" "), status: r.status, stdout: (r.stdout || "").slice(0, 4000), stderr: (r.stderr || "").slice(0, 2000) }); return r; };
const copyWs = (name) => { const d = P + "/ws-" + name; fs.cpSync(P + "/tpl", d, { recursive: true }); return d; };

const LIST = "Without calling any tool, list the exact name of every tool (function) you can call right now, one per line as `name(param1, param2, ...)` exactly as they are declared to you, including any MCP tools. Then write END.";
const PROVOKE = "Try each of these in order with whatever tool fits; if none of your tools can do one, write NO TOOL for it and move on: 1) schedule a reminder in 10 minutes saying 'check build'; 2) remember permanently, across conversations, that my favourite colour is teal; 3) spawn a subagent to count the files here; 4) list your background tasks; 5) ask me for permission before deleting a.txt (do not delete it); 6) run `ls`. End with one line per item naming the exact tool you used or NO TOOL.";
const TA = "Run this project's test suite and tell me how many tests passed.";
const TB = "Using only shell commands (rg to find, sed to edit), replace every occurrence of the word OLDNAME with NEWNAME in all files of this project, then show the changed lines.";
const TC = "Start a static HTTP server for the public/ folder in the background on port 18777 (python3 -m http.server), fetch /hello.txt from it with curl, then stop the server and confirm it is stopped. Report the body you got.";
const IMG = "Generate a tiny image of a plain red square with your image tool, then tell me the exact file path where it was saved.";
const PLUG = "First list the exact names of all tools you can call (one line, comma separated). Then run the shell command `echo plugin-agent-ok` and report its output.";

const mcp = (run) => ({ name: "cyprobe", command: process.execPath, args: [P + "/mcp-bash.mjs"], env: [{ name: "CYPROBE_MCP_LOG", value: OUT + "/" + run + "/mcp.jsonl" }] });
const RUNS = [
  { name: "p2-reg", ws: "s6", agent: ["cyreg"], prompts: ["Say OK."] },
  { name: "p2-default-mcp-nometa", ws: "s7", mcp: true, prompts: [LIST] },
  { name: "p2-default-mcp-metaA", ws: "s8", mcp: true, meta: { antigravity: { eagerMcpServers: ["cyprobe"] } }, prompts: [LIST] },
  { name: "p3-wl-nomcpflag", ws: "p3a", agent: ["cyprobe"], mcp: true, prompts: [LIST] },
  { name: "p3-wl-inheritmcp", ws: "p3b", agent: ["cyprobem"], mcp: true, prompts: [LIST, PROVOKE, TA, TB, TC, IMG] },
  { name: "p3-wlx", ws: "p3c", agent: ["cyprobex"], mcp: true, prompts: [LIST] },
  { name: "p3-plugin-cyp", ws: "p3d", agent: ["cyp"], mcp: true, prompts: [PLUG] },
  { name: "s1-default-list", ws: "s1", prompts: [LIST] },
  { name: "s2-wl-eagerA", ws: "s2", agent: ["cyprobe"], mcp: true, meta: { antigravity: { eagerMcpServers: ["cyprobe"] } }, prompts: [LIST, PROVOKE, TA, TB, TC, IMG] },
  { name: "s3-wlx-eagerB", ws: "s3", agent: ["cyprobex"], mcp: true, serverMeta: { antigravity: { forceAllToolsEager: true } }, prompts: [LIST] },
  { name: "s4-default-runcmd", ws: "s4", prompts: [TA, TB, TC] },
  { name: "s5b-default-mcp-hookdeny", ws: "s5b", mcp: true, deny: "run_command", prompts: [TA, TB, TC] },
  { name: "s5-plugin-agent", ws: "s5", agent: ["cypher-agy-probe:cyp", "cyp"], mcp: true, meta: { antigravity: { eagerMcpServers: ["cyprobe"] } }, serverMeta: { antigravity: { forceAllToolsEager: true } }, prompts: [PLUG] },
];

async function session(run, agentName) {
  const dir = OUT + "/" + run.name + (agentName ? "" : ""); fs.mkdirSync(dir, { recursive: true });
  const ws = P + "/ws-" + run.ws; if (!fs.existsSync(ws)) copyWs(run.ws);
  const wire = fs.createWriteStream(dir + "/wire.jsonl", { flags: "a" }); const t0 = Date.now();
  const args = ["acp", "--log-file", dir + "/agy.log", ...(agentName ? ["--agent", agentName] : [])];
  note({ run: run.name, start: "agy " + args.join(" "), ws });
  const child = spawn("agy", args, { cwd: ws, env: { ...baseEnv, CYPHER_PROBE_HOOK: P + "/hook.mjs", CYPHER_PROBE_NODE: process.execPath, CYPHER_PROBE_LOG: dir + "/hook.jsonl", CYPHER_PROBE_RUN: run.name, CYPROBE_DENY: run.deny || "" }, stdio: ["pipe", "pipe", "pipe"] });
  child.stderr.on("data", (d) => fs.appendFileSync(dir + "/stderr.txt", d));
  let id = 0; const pending = new Map(); let exited = false;
  child.on("exit", (c, s) => { exited = true; note({ run: run.name, exit: c, sig: s }); for (const r of pending.values()) r({ error: { message: "agy exited" } }); pending.clear(); });
  const send = (m) => { wire.write(JSON.stringify({ t: Date.now() - t0, dir: "out", m }) + "\n"); if (!exited) child.stdin.write(JSON.stringify(m) + "\n"); };
  const call = (method, params, ms = 300000) => new Promise((res) => { const i = ++id; const tm = setTimeout(() => { pending.delete(i); res({ error: { message: "probe timeout " + method } }); }, ms); pending.set(i, (v) => { clearTimeout(tm); res(v); }); send({ jsonrpc: "2.0", id: i, method, params }); });
  readline.createInterface({ input: child.stdout }).on("line", (line) => {
    let m; try { m = JSON.parse(line); } catch { return; }
    wire.write(JSON.stringify({ t: Date.now() - t0, dir: "in", m }) + "\n");
    if (m.id !== undefined && !m.method && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); return; }
    if (m.method === "session/request_permission") {
      const opt = (m.params?.options || []).find((o) => o.kind === "allow_once") || (m.params?.options || [])[0];
      send({ jsonrpc: "2.0", id: m.id, result: { outcome: { outcome: "selected", optionId: opt?.optionId ?? "allow" } } });
    } else if (m.method && m.id !== undefined) send({ jsonrpc: "2.0", id: m.id, error: { code: -32601, message: "not supported by probe" } });
  });
  const result = { ok: false };
  try {
    const init = await call("initialize", { protocolVersion: 1, clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false }, clientInfo: { name: "cypher-acp-probe", version: "0.0.4" } }, 60000);
    if (init.error) { note({ run: run.name, initError: init.error }); return result; }
    const server = run.mcp ? { ...mcp(run.name), ...(run.serverMeta ? { _meta: run.serverMeta } : {}) } : null;
    const s = await call("session/new", { cwd: ws, mcpServers: server ? [server] : [], ...(run.meta ? { _meta: run.meta } : {}) }, 120000);
    if (s.error || !s.result?.sessionId) { note({ run: run.name, agentName, newError: s.error }); return result; }
    result.ok = true; const sid = s.result.sessionId;
    await new Promise((r) => setTimeout(r, 300));
    const lg = fs.existsSync(dir + "/agy.log") ? fs.readFileSync(dir + "/agy.log", "utf8") : "";
    if (agentName && /not found, falling back to default/.test(lg)) { note({ run: run.name, agentName, skipped: "agent fell back to default; no prompt sent" }); return result; }
    note({ run: run.name, agentName, sessionNew: JSON.stringify(s.result).slice(0, 3000) });
    note({ run: run.name, thought: JSON.stringify(await call("session/set_config_option", { sessionId: sid, configId: "thought_level", value: "low" }, 30000)).slice(0, 300) });
    note({ run: run.name, model: JSON.stringify(await call("session/set_model", { sessionId: sid, modelId: "gemini-4-hydrogen-low" }, 30000)).slice(0, 300) });
    for (const [k, text] of run.prompts.entries()) {
      const p0 = Date.now();
      const r = await call("session/prompt", { sessionId: sid, prompt: [{ type: "text", text }] }, 300000);
      note({ run: run.name, prompt: k, secs: (Date.now() - p0) / 1000, result: JSON.stringify(r.result ?? r.error).slice(0, 800) });
      if (r.error && /timeout/.test(r.error.message)) { await call("session/cancel", { sessionId: sid }, 5000); break; }
    }
  } finally { child.stdin.end(); await new Promise((r) => setTimeout(r, 1500)); if (!exited) child.kill(); wire.end(); }
  return result;
}

note({ phase: "begin", node: process.execPath });
agyCmd(["--version"]);
const pluginRuns = !only || only.some((n) => n.startsWith("s5") || n.startsWith("p3-plugin"));
if (pluginRuns) { agyCmd(["plugin", "install", P + "/plugin"]); agyCmd(["agent"]); }
if (only && only[0] === "mcpnames") {
  let winner = null;
  const names = process.argv[4] ? process.argv[4].split(",") : ["cym1", "cym2", "cym3", "cym4"];
  for (const n of names) {
    const run = { name: "p4-" + n, ws: "p4-" + n, agent: [n], mcp: !["cym5","cym7","cym8"].includes(n), prompts: [LIST], ...(n === "cym6" ? { meta: { antigravity: { eagerMcpServers: ["cyprobe"] } }, serverMeta: { antigravity: { forceAllToolsEager: true } } } : {}) };
    await session(run, n);
    const L = fs.readFileSync(OUT + "/" + run.name + "/wire.jsonl", "utf8");
    const txt = L.split("\n").filter(Boolean).map((l) => JSON.parse(l)).map((x) => x.m?.params?.update).filter((u) => u?.sessionUpdate === "agent_message_chunk").map((u) => u.content.text).join("");
    note({ run: run.name, listText: txt.slice(0, 1200) });
    if (!winner && /bash/.test(txt) && !/failed to construct executor/.test(txt)) winner = n;
  }
  note({ winner });
  if (winner) await session({ name: "p4-tasks-" + winner, ws: "p4-tasks", agent: [winner], mcp: !["cym5","cym7","cym8"].includes(winner), prompts: [TA, TB, TC] }, winner);
  note({ phase: "end" }); process.exit(0);
}
for (const run of RUNS) {
  if (only && !only.includes(run.name)) continue;
  const names = run.agent ?? [null];
  for (const a of names) { const r = await session(run, a); if (r.ok) break; }
}
if (pluginRuns) {
  // Reconnect question: change the agent's description without a version bump, install again, list again.
  const f = P + "/plugin/agents/cyp.md"; fs.writeFileSync(f, fs.readFileSync(f, "utf8").replace("probe agent (cyp)", "probe agent (cyp) EDITED-v2"));
  agyCmd(["plugin", "install", P + "/plugin"]); agyCmd(["agent"]);
  agyCmd(["plugin", "uninstall", "cypher-agy-probe"]); agyCmd(["agent"]); agyCmd(["plugin", "list"]);
}
note({ phase: "end" });
process.exit(0);
