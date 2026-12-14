// Summarise a run's wire.jsonl: per prompt, the model text and every tool call (title, kind, rawInput) and status.
import fs from "node:fs";
const dir = process.argv[2]; const full = process.argv[3] === "full";
const L = fs.readFileSync(dir + "/wire.jsonl", "utf8").trim().split("\n").map((l) => JSON.parse(l));
let k = -1; let text = ""; const flush = () => { if (text.trim()) console.log("  TEXT:", full ? text : text.slice(0, 1500).replace(/\n/g, "\n        ")); text = ""; };
for (const x of L) {
  const m = x.m;
  if (x.dir === "out" && m.method === "session/prompt") { flush(); k++; console.log(`\n== prompt ${k} (t=${x.t}): ${m.params.prompt[0].text.slice(0, 80)}`); continue; }
  if (x.dir === "in" && m.method === "session/request_permission") { flush(); console.log("  PERM:", JSON.stringify(m.params.toolCall).slice(0, 300), "opts:", (m.params.options || []).map((o) => o.optionId + "/" + o.kind).join(",")); continue; }
  const u = m?.params?.update; if (!u) { if (x.dir === "in" && m.result?.stopReason) { flush(); console.log("  END", m.result.stopReason, JSON.stringify(m.result.usage || {})); } continue; }
  if (u.sessionUpdate === "agent_message_chunk") text += u.content?.text ?? "";
  else if (u.sessionUpdate === "tool_call" || u.sessionUpdate === "tool_call_update") {
    if (u.sessionUpdate === "tool_call" || u.status === "completed" || u.status === "failed" || u.rawInput) {
      flush();
      const out = u.content ? JSON.stringify(u.content).slice(0, full ? 600 : 200) : "";
      console.log(`  ${u.sessionUpdate === "tool_call" ? "CALL" : "UPD "} ${u.toolCallId?.slice(0, 8)} ${u.status ?? ""} kind=${u.kind ?? ""} title=${JSON.stringify(u.title ?? "")} raw=${JSON.stringify(u.rawInput ?? "").slice(0, full ? 800 : 300)} ${out}`);
    }
  } else if (u.sessionUpdate === "plan") console.log("  PLAN", JSON.stringify(u).slice(0, 200));
}
flush();
