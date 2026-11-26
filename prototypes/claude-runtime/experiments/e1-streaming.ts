// Experiment 1 (one long-lived session):
//  A per-token partial events; B user message injected while a tool runs;
//  C interrupt() mid-generation; D interrupt() mid-tool; after each, the session must still answer.
import { JsonlLog } from "../lib/log.ts";
import { side } from "../lib/cypher-mcp.ts";
import { Session, assistantText } from "../lib/session.ts";

const log = new JsonlLog("e1-streaming");
const s = new Session({ log });
const sideNext = (type: string) => new Promise<void>((r) => side.once("event", function h(e: any) { e.type === type ? r() : side.once("event", h); }));
const isDelta = (m: any) => m.type === "stream_event" && m.event?.type === "content_block_delta" && m.event.delta?.type === "text_delta";

// A: streaming deltas
log.note("A start");
let from = s.messages.length;
let { result } = await s.turn("Count from 1 to 40, numbers separated by single spaces, nothing else.");
const deltas = s.messages.slice(from).filter((x) => isDelta(x.m));
log.note("A done", { deltas: deltas.length, firstDeltaT: deltas[0]?.t, lastDeltaT: deltas.at(-1)?.t, sample: deltas.slice(0, 5).map((d: any) => d.m.event.delta.text), subtype: result.subtype });

// B: inject a user message while a tool is running
log.note("B start");
from = s.messages.length;
const bRes1 = s.waitResult(240_000);
const bStarted = sideNext("start");
s.send("Call mcp__cypher__exec once with command: sleep 15; echo slept-ok\nThen reply with its output.");
await bStarted;
await new Promise((r) => setTimeout(r, 3000));
const injected = s.send("Also: end your reply with the word BANANA.");
log.note("B injected", { injected });
const r1 = await bRes1;
log.note("B first result", { subtype: r1.subtype, text: assistantText(s, from) });
// Is there a second result (the injected message ran as its own turn)?
try {
  const r2 = await s.waitResult(60_000);
  log.note("B second result", { subtype: r2.subtype, text: assistantText(s, from) });
} catch {
  log.note("B no second result within 60s");
}

// C: interrupt mid-generation
log.note("C start");
from = s.messages.length;
const cRes = s.waitResult(120_000);
let n = 0;
const fifth = s.waitFor((m) => isDelta(m) && ++n === 5);
s.send("Write a 400-word story about a lighthouse keeper.");
await fifth;
const tInt = Date.now();
const receipt = await s.q.interrupt();
log.note("C interrupt() resolved", { ms: Date.now() - tInt, receipt });
const cr = await cRes;
log.note("C result", { subtype: cr.subtype, ms_after_interrupt: Date.now() - tInt, text: assistantText(s, from).slice(0, 200) });
from = s.messages.length;
({ result } = await s.turn("Reply with exactly: still-alive"));
log.note("C after", { text: assistantText(s, from), subtype: result.subtype });

// D: interrupt mid-tool
log.note("D start");
from = s.messages.length;
const dRes = s.waitResult(120_000);
const dStarted = sideNext("start");
s.send("Call mcp__cypher__exec once with command: sleep 40; echo should-not-finish\nThen reply with its output.");
await dStarted;
await new Promise((r) => setTimeout(r, 2000));
const tInt2 = Date.now();
const receipt2 = await s.q.interrupt();
log.note("D interrupt() resolved", { ms: Date.now() - tInt2, receipt: receipt2 });
const dr = await dRes;
log.note("D result", { subtype: dr.subtype, ms_after_interrupt: Date.now() - tInt2 });
from = s.messages.length;
({ result } = await s.turn("Reply with exactly: alive-after-tool-interrupt. Then say in one short sentence what happened to your last command."));
log.note("D after", { text: assistantText(s, from), subtype: result.subtype });

s.close();
await s.done;
console.log(log.path);
