// Phase 2a probes (runtime redesign, 2026-11-26). One probe per argv[2]:
//   meta     a. what an SDK MCP handler's `extra` carries (tool_use_id in `_meta`?)
//   allow    b. does a PreToolUse `allow` skip CC's own canUseTool prompt (Read outside cwd, WebFetch)
//   hook150  c. PreToolUse that sleeps 150 s, then allows
//   config   d. CLAUDE_CONFIG_DIR = a Cypher-owned dir: auth, transcript location, resume by id
//   fast     e. fast mode per session: settings.fastMode, applyFlagSettings, fast_mode_state
//   steer    f. a steer injected while a tool runs: exact stream events around the fold
//   steernow f'. the same with priority "now"
// Logs: $RR_LOG_ROOT/e7-<probe>/<stamp>.jsonl (run.sh sets RR_LOG_ROOT to …/phase2 when asked).
import { existsSync, mkdirSync, readdirSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { createSdkMcpServer, tool, getSessionMessages } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";
import { JsonlLog, LOG_ROOT } from "../lib/log.ts";
import { PolicyService } from "../lib/policy.ts";
import { cypherMcp, side } from "../lib/cypher-mcp.ts";
import { Session, assistantText } from "../lib/session.ts";

const probe = process.argv[2];
const log = new JsonlLog(`e7-${probe}`);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** A probe tool that dumps everything the handler receives besides its args. */
function probeServer() {
  const dump = (x: unknown, depth = 0): unknown => {
    if (depth > 4) return "…";
    if (x === null || typeof x !== "object") return typeof x === "function" ? "[function]" : x;
    if (x instanceof AbortSignal) return { AbortSignal: { aborted: x.aborted } };
    if (Array.isArray(x)) return x.map((v) => dump(v, depth + 1));
    return Object.fromEntries(Object.entries(x).map(([k, v]) => [k, dump(v, depth + 1)]));
  };
  const t = tool(
    "probe",
    "Diagnostic probe. Call it when asked; it echoes its note.",
    { note: z.string() },
    async ({ note }, extra: any) => {
      log.write("mcp.probe.extra", { note, keys: Object.keys(extra ?? {}), extra: dump(extra) });
      return { content: [{ type: "text", text: `probe ok: ${note}` }] };
    },
    { annotations: { readOnlyHint: true } },
  );
  return createSdkMcpServer({ name: "cypher", version: "0.0.1", tools: [t], alwaysLoad: true });
}

function toolUseIds(s: Session) {
  return s.messages
    .filter((x) => x.m.type === "assistant")
    .flatMap((x) => ((x.m as any).message.content as any[]).filter((c) => c.type === "tool_use").map((c) => ({ id: c.id, name: c.name, input: c.input })));
}

function findFiles(dir: string, name: string, out: string[] = [], depth = 0): string[] {
  if (depth > 5 || !existsSync(dir)) return out;
  for (const e of readdirSync(dir)) {
    const p = join(dir, e);
    let st;
    try { st = statSync(p); } catch { continue; }
    if (st.isDirectory()) findFiles(p, name, out, depth + 1);
    else if (e.includes(name)) out.push(p);
  }
  return out;
}

if (probe === "meta") {
  const s = new Session({ log, options: { mcpServers: { cypher: probeServer() }, thinking: { type: "disabled" } } });
  const { result } = await s.turn("Call mcp__cypher__probe once with note \"one\". Then reply with exactly: done");
  log.note("meta result", { subtype: result.subtype, toolUses: toolUseIds(s), text: assistantText(s) });
  s.close(); await s.done;
} else if (probe === "allow") {
  // Hook answers allow for Read (outside cwd) and WebFetch; canUseTool would deny, so a canUseTool call shows up as a denial.
  const policy = new PolicyService(log, [
    { tool: "Read", via: "PreToolUse", action: { kind: "allow" } },
    { tool: "WebFetch", via: "PreToolUse", action: { kind: "allow" } },
    { tool: /.*/, via: "canUseTool", action: { kind: "deny", message: "canUseTool says no" } },
  ]);
  const s = new Session({ log, policy, options: { thinking: { type: "disabled" } } });
  let r = await s.turn("Use the Read tool on /etc/hosts and reply with its first line only.");
  log.note("allow Read outside cwd", { subtype: r.result.subtype, text: assistantText(s).slice(-300) });
  const from = s.messages.length;
  r = await s.turn("Use the WebFetch tool on https://example.com with prompt \"title?\" and reply with the page title only.");
  log.note("allow WebFetch", { subtype: r.result.subtype, text: assistantText(s, from).slice(-300) });
  s.close(); await s.done;
} else if (probe === "hook150") {
  const policy = new PolicyService(log, [{ tool: "mcp__cypher__probe", via: "PreToolUse", action: { kind: "allow" }, delayMs: 150_000 }]);
  const s = new Session({ log, policy, options: { mcpServers: { cypher: probeServer() }, thinking: { type: "disabled" } } });
  const t0 = Date.now();
  const { result } = await s.turn("Call mcp__cypher__probe once with note \"late\". Then reply with the tool's output verbatim.", 400_000);
  log.note("hook150 result", { subtype: result.subtype, ms: Date.now() - t0, text: assistantText(s).slice(-400) });
  s.close(); await s.done;
} else if (probe === "config") {
  const dir = join(LOG_ROOT, "cc-config");
  mkdirSync(dir, { recursive: true });
  const env = { CLAUDE_CONFIG_DIR: dir };
  const s1 = new Session({ log, options: { thinking: { type: "disabled" }, env } });
  const r1 = await s1.turn("Remember the word MANGO. Reply with exactly: noted");
  const sid = s1.sessionId!;
  log.note("config turn1", { subtype: r1.result.subtype, sid, text: assistantText(s1), init: (s1.messages.find((x) => x.m.type === "system") as any)?.m?.apiKeySource });
  s1.close(); await s1.done;
  const inCypher = findFiles(dir, sid);
  const inHome = findFiles(join(homedir(), ".claude", "projects"), sid);
  log.note("config transcript", { inCypher, inHome, dirTop: readdirSync(dir) });
  // resume by id, same config dir
  const s2 = new Session({ log, options: { thinking: { type: "disabled" }, env, resume: sid } });
  const r2 = await s2.turn("What word did I ask you to remember? Reply with the word only.");
  log.note("config resume", { subtype: r2.result.subtype, sid2: s2.sessionId, text: assistantText(s2) });
  s2.close(); await s2.done;
  // getSessionMessages needs the same env to find it?
  try {
    const before = process.env.CLAUDE_CONFIG_DIR;
    process.env.CLAUDE_CONFIG_DIR = dir;
    const msgs = await getSessionMessages(sid, {});
    process.env.CLAUDE_CONFIG_DIR = before;
    log.note("config getSessionMessages (CLAUDE_CONFIG_DIR in parent env)", { n: msgs.length });
  } catch (e) { log.note("config getSessionMessages failed", { error: String(e) }); }
  // a resume WITHOUT the config dir should not find it
  const s3 = new Session({ log, options: { thinking: { type: "disabled" }, resume: sid } });
  try {
    const r3 = await s3.turn("What word did I ask you to remember? Reply with the word only.", 60_000);
    log.note("config resume without dir", { subtype: r3.result.subtype, text: assistantText(s3), errors: r3.result.errors });
  } catch (e) { log.note("config resume without dir failed", { error: String(e) }); }
  s3.close(); await s3.done;
} else if (probe === "fast") {
  const s = new Session({ log, options: { thinking: { type: "disabled" }, settings: { disableClaudeAiConnectors: true, fastMode: true } as any } });
  try { log.note("supportedModels", { models: await (s.q as any).supportedModels() }); } catch (e) { log.note("supportedModels failed", { error: String(e) }); }
  const r = await s.turn("Reply with exactly: ok");
  const init: any = s.messages.find((x) => x.m.type === "system" && (x.m as any).subtype === "init")?.m;
  log.note("fast haiku settings.fastMode", { init_fast: init?.fast_mode_state, init_reason: init?.fast_mode_disabled_reason, result_fast: r.result.fast_mode_state, result_reason: r.result.fast_mode_disabled_reason, model: init?.model });
  try {
    await (s.q as any).applyFlagSettings({ fastMode: false });
    const r2 = await s.turn("Reply with exactly: ok2");
    log.note("after applyFlagSettings fastMode:false", { result_fast: r2.result.fast_mode_state, result_reason: r2.result.fast_mode_disabled_reason });
    await (s.q as any).applyFlagSettings({ fastMode: true });
    const r3 = await s.turn("Reply with exactly: ok3");
    log.note("after applyFlagSettings fastMode:true", { result_fast: r3.result.fast_mode_state, result_reason: r3.result.fast_mode_disabled_reason });
  } catch (e) { log.note("applyFlagSettings failed", { error: String(e) }); }
  s.close(); await s.done;
  if (process.argv[3]) {
    const m = process.argv[3];
    const s2 = new Session({ log, options: { model: m, thinking: { type: "disabled" }, settings: { disableClaudeAiConnectors: true, fastMode: true } as any } });
    const r = await s2.turn("Reply with exactly: ok");
    const init2: any = s2.messages.find((x) => x.m.type === "system" && (x.m as any).subtype === "init")?.m;
    log.note(`fast ${m} settings.fastMode`, { init_fast: init2?.fast_mode_state, init_reason: init2?.fast_mode_disabled_reason, result_fast: r.result.fast_mode_state, result_reason: r.result.fast_mode_disabled_reason, model: init2?.model, msgModel: (s2.messages.find((x) => x.m.type === "assistant")?.m as any)?.message?.model });
    s2.close(); await s2.done;
  }
} else if (probe === "steer" || probe === "steernow") {
  const s = new Session({ log, options: { thinking: { type: "disabled" }, extraArgs: { "replay-user-messages": null } } });
  const started = new Promise<void>((r) => side.on("event", (e: any) => e.tool === "exec" && e.type === "start" && r()));
  const res = s.waitResult(240_000);
  const first = s.send("Call mcp__cypher__exec once with command: sleep 8; echo slept-ok\nThen reply with its output.");
  await started;
  await sleep(2000);
  const steer = s.send("Also: end your reply with the word BANANA.", probe === "steernow" ? { priority: "now" } as any : {});
  const r = await res;
  log.note("steer first result", { first, steer, subtype: r.subtype, user_message_uuid: r.user_message_uuid, user_message_uuids: r.user_message_uuids, text: assistantText(s) });
  try { const r2 = await s.waitResult(30_000); log.note("steer second result", { subtype: r2.subtype, user_message_uuids: r2.user_message_uuids }); } catch { log.note("steer no second result in 30s"); }
  // compact timeline for the doc
  const tl = s.messages.map(({ t, m }: any) => {
    const ev = m.type === "stream_event" ? m.event : undefined;
    return {
      t, type: m.type, subtype: m.subtype, uuid: m.uuid, user_message_uuid: m.user_message_uuid, isReplay: m.isReplay,
      ev: ev?.type, msgId: ev?.message?.id ?? m.message?.id, blocks: m.message?.content && Array.isArray(m.message.content) ? m.message.content.map((c: any) => c.type + (c.text ? ":" + c.text.slice(0, 40) : "")) : typeof m.message?.content === "string" ? ["text:" + m.message.content.slice(0, 40)] : undefined,
    };
  }).filter((x: any) => x.type !== "stream_event" || ["message_start", "message_stop"].includes(x.ev) || x.user_message_uuid);
  log.write("steer.timeline", tl);
  s.close(); await s.done;
} else {
  console.error("unknown probe", probe); process.exit(2);
}
console.log(log.path);
