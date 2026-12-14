import fs from "node:fs";
let input = ""; for await (const c of process.stdin) input += c;
let m = {}; try { m = JSON.parse(input); } catch {}
fs.appendFileSync(process.env.CYPHER_PROBE_LOG, JSON.stringify({ t: Date.now(), stdin: m, cwdOfHook: process.cwd(), env_agent: process.env.CYPHER_PROBE_RUN || null }) + "\n");
const deny = (process.env.CYPROBE_DENY || "").split(",").filter(Boolean);
if (deny.includes(m.toolCall?.name)) process.stdout.write(JSON.stringify({ decision: "deny", reason: "This tool is turned off here. Run shell commands with the mcp_cyprobe_bash tool instead." }));
else process.stdout.write(JSON.stringify({ decision: "allow", reason: "probe" }));
