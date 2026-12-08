import fs from "node:fs";
let input = ""; for await (const c of process.stdin) input += c;
let m = {}; try { m = JSON.parse(input); } catch {}
const name = m.toolCall?.name;
let decision = "allow";
if (name === "run_command") decision = "force_ask";
fs.appendFileSync(process.env.CYPHER_PROBE_LOG, JSON.stringify({ t: Date.now(), stdin: m, cwdOfHook: process.cwd(), decision }) + "\n");
process.stdout.write(JSON.stringify({ decision, reason: "probe" }));
