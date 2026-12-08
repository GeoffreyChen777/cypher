// Probe 3: hook id vs ACP toolCallId; default policy for workspace read/write with an `allow` (deferring) hook; set_config_option / set_model.
import { spawn } from "node:child_process"; import fs from "node:fs"; import readline from "node:readline";
const [ws, out] = process.argv.slice(2);
const wire = fs.createWriteStream(out + "/wire.jsonl"); const t0 = Date.now();
const child = spawn("agy", ["acp"], { cwd: ws, env: { ...process.env, CYPHER_PROBE_HOOK: out + "/../hook.mjs", CYPHER_PROBE_NODE: process.execPath, CYPHER_PROBE_LOG: out + "/hook.jsonl" }, stdio: ["pipe", "pipe", "pipe"] });
child.stderr.on("data", (d) => fs.appendFileSync(out + "/stderr.txt", d));
let id = 0; const pending = new Map();
const send = (m) => { wire.write(JSON.stringify({ t: Date.now() - t0, dir: "out", m }) + "\n"); child.stdin.write(JSON.stringify(m) + "\n"); };
const call = (method, params) => new Promise((res) => { const i = ++id; pending.set(i, res); send({ jsonrpc: "2.0", id: i, method, params }); });
readline.createInterface({ input: child.stdout }).on("line", (line) => {
  let m; try { m = JSON.parse(line); } catch { return; }
  wire.write(JSON.stringify({ t: Date.now() - t0, dir: "in", m }) + "\n");
  if (m.id !== undefined && !m.method && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); return; }
  if (m.method === "session/request_permission") send({ jsonrpc: "2.0", id: m.id, result: { outcome: { outcome: "selected", optionId: "allow" } } });
  else if (m.method && m.id !== undefined) send({ jsonrpc: "2.0", id: m.id, error: { code: -32601, message: "not supported by probe" } });
});
const timer = setTimeout(() => { console.log("TIMEOUT"); child.kill(); process.exit(2); }, 150000);
const init = await call("initialize", { protocolVersion: 1, clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false, elicitation: { form: {} } }, clientInfo: { name: "cypher-acp-probe", version: "0.0.3" } });
console.log("authMethods", JSON.stringify(init.result?.authMethods?.map((a) => a.id)));
const s = await call("session/new", { cwd: ws, mcpServers: [] });
const sid = s.result.sessionId;
console.log("configOptions", JSON.stringify(s.result.configOptions).slice(0, 1500));
console.log("set thought", JSON.stringify(await call("session/set_config_option", { sessionId: sid, configId: "thought_level", value: "low" })).slice(0, 600));
console.log("set model", JSON.stringify(await call("session/set_model", { sessionId: sid, modelId: "gemini-4-hydrogen-low" })).slice(0, 400));
const r = await call("session/prompt", { sessionId: sid, prompt: [{ type: "text", text: "Do exactly three tool calls, in order: 1) read the file a.txt with your file-reading tool; 2) write a new file b.txt containing exactly the text you read; 3) run the shell command `echo cy-probe`. Then reply DONE." }] });
console.log("prompt", JSON.stringify(r.result ?? r.error));
clearTimeout(timer); child.stdin.end(); setTimeout(() => { child.kill(); process.exit(0); }, 1500);
