// Experiment 4: fork / edit. Three user turns with our own uuids, then
//  F1 forkSession(upToMessageId = turn-2 assistant uuid) + resume
//  F2 resume + resumeSessionAt = turn-2 assistant uuid + forkSession: true
//  F3 forkSession(upToMessageId = OUR uuid of the turn-2 user message), then send a replacement turn
// and check the model does not know turn 3. Also records which uuids the SDK hands back.
import { forkSession, getSessionMessages } from "@anthropic-ai/claude-agent-sdk";
import { JsonlLog, WORK_DIR } from "../lib/log.ts";
import { Session, assistantText } from "../lib/session.ts";

const log = new JsonlLog("e4-fork");
const s = new Session({ log, options: { extraArgs: { "replay-user-messages": null } } });
const turns: { ours: string; from: number; to: number }[] = [];
for (const text of [
  "Fact one: the cat is named Alpha. Reply OK only.",
  "Fact two: the dog is named Bravo. Reply OK only.",
  "Fact three: the bird is named Charlie. Reply OK only.",
]) {
  const from = s.messages.length;
  const { uuid } = await s.turn(text);
  turns.push({ ours: uuid, from, to: s.messages.length });
}
const sid = s.sessionId!;
s.close();
await s.done;

// What came back on the stream for each turn.
const perTurn = turns.map((t, i) => {
  const ms = s.messages.slice(t.from, t.to).map((x) => x.m as any);
  return {
    turn: i + 1,
    ours: t.ours,
    userEcho: ms.filter((m) => m.type === "user").map((m) => ({ uuid: m.uuid, isReplay: m.isReplay })),
    streamUserMessageUuid: ms.filter((m) => m.type === "stream_event" && m.user_message_uuid).map((m) => m.user_message_uuid),
    assistant: ms.filter((m) => m.type === "assistant").map((m) => ({ uuid: m.uuid, user_message_uuid: m.user_message_uuid })),
    result: ms.filter((m) => m.type === "result").map((m) => ({ uuid: m.uuid })),
  };
});
log.write("uuids_per_turn", perTurn);
const transcript = await getSessionMessages(sid, { dir: WORK_DIR });
log.write("transcript", transcript.map((m: any) => ({ type: m.type, uuid: m.uuid, parent: m.parent_tool_use_id, content: JSON.stringify(m.message?.content ?? "").slice(0, 120) })));
const inTranscript = turns.map((t) => transcript.some((m: any) => m.uuid === t.ours));
log.note("our uuids present in transcript", { inTranscript });
const turn2Assistant = perTurn[1].assistant.at(-1)!.uuid;

async function ask(label: string, options: Record<string, unknown>, question = "List every animal name I told you, comma separated, nothing else.") {
  const f = new Session({ log, options: options as any });
  const from = f.messages.length;
  const { result } = await f.turn(question);
  log.note(label, { text: assistantText(f, from), sessionId: f.sessionId, subtype: result.subtype, errors: result.errors });
  f.close();
  await f.done;
  return f.sessionId;
}

const f1 = await forkSession(sid, { dir: WORK_DIR, upToMessageId: turn2Assistant });
log.note("F1 forkSession", { f1, upTo: turn2Assistant });
await ask("F1 answer (fork up to turn-2 assistant)", { resume: f1.sessionId });

await ask("F2 answer (resumeSessionAt turn-2 assistant + forkSession)", { resume: sid, resumeSessionAt: turn2Assistant, forkSession: true });

try {
  const f3 = await forkSession(sid, { dir: WORK_DIR, upToMessageId: turns[1].ours });
  log.note("F3 forkSession by our user uuid", { f3 });
  await ask("F3 answer (fork up to OUR turn-2 user uuid; replacement turn)", { resume: f3.sessionId }, "Correction: the dog is named Delta. Now list every animal name I told you, comma separated, nothing else.");
} catch (e) {
  log.note("F3 failed", { error: String(e) });
}
// Original must be untouched.
await ask("Original after forks", { resume: sid });
console.log(log.path);
