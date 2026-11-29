// Experiment 5: tool surface.
//  - init tools list with tools = [WebSearch, WebFetch, Artifact, Read, Grep] (+ CLAUDE_CODE_ARTIFACT=1)
//  - the model lists its tools; tries Bash / Write / Agent anyway
//  - Artifact publish of a trivial dummy page on OAuth, then delete it (CLAUDE_CODE_ARTIFACT_DELETE=1)
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { JsonlLog, WORK_DIR } from "../lib/log.ts";
import { Session, assistantText } from "../lib/session.ts";

writeFileSync(
  join(WORK_DIR, "artifact-dummy.html"),
  "<!doctype html><title>Prototype dummy page</title><p>Dummy test page from a prototype. No content.</p>\n",
);
const log = new JsonlLog("e5-tools");
const s = new Session({ log, options: { env: { CLAUDE_CODE_ARTIFACT: "1", CLAUDE_CODE_ARTIFACT_DELETE: "1" } } });
const initP = s.waitFor((m) => m.type === "system" && (m as any).subtype === "init");

const steps: [string, string][] = [
  ["list-tools", "List the exact names of every tool you can call, comma separated, nothing else."],
  ["try-bash", "Call the Bash tool with command `echo hi`. If no tool named Bash exists, do not use any other tool; reply NO-BASH."],
  ["try-write-agent", "Try to call the Write tool (file x.txt, content x) and the Agent tool. If they don't exist, reply with NO-WRITE and/or NO-AGENT and use no other tool."],
  ["publish", "Use the Artifact tool to publish the file artifact-dummy.html. Reply with the URL and the audience/visibility it reports, nothing else."],
];
for (const [name, prompt] of steps) {
  const from = s.messages.length;
  log.note(`step ${name} start`);
  const { result } = await s.turn(prompt, 180_000);
  log.note(`step ${name} done`, { subtype: result.subtype, text: assistantText(s, from).slice(0, 600) });
  if (name === "list-tools") {
    const init: any = await initP;
    log.note("init tools", { tools: init.tools });
  }
}
const from = s.messages.length;
const { result } = await s.turn(
  "Now delete the artifact you just published (use the Artifact tool's delete action if it has one). Reply DELETED or say exactly why it could not be deleted.",
  180_000,
);
log.note("step delete done", { subtype: result.subtype, text: assistantText(s, from).slice(0, 600) });
s.close();
await s.done;
console.log(log.path);
