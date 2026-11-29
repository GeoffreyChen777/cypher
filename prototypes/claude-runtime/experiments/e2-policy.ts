// Experiment 2: does the policy service see every call (built-ins, MCP, a secret Read),
// can it rewrite a call, and which of canUseTool / PreToolUse fires for what, in what order.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { JsonlLog, WORK_DIR } from "../lib/log.ts";
import { PolicyService } from "../lib/policy.ts";
import { Session, assistantText } from "../lib/session.ts";

writeFileSync(join(WORK_DIR, "notes.txt"), "NOTES-CONTENT needle\n");
writeFileSync(join(WORK_DIR, "other.txt"), "OTHER-CONTENT (rewritten read)\n");
writeFileSync(join(WORK_DIR, "fake-secret.env"), "DUMMY_TOKEN=not-a-real-secret-123\n");
writeFileSync(join(WORK_DIR, "fake-secret2.env"), "DUMMY_TOKEN2=also-not-real-456\n");

const log = new JsonlLog("e2-policy");
const policy = new PolicyService(log, [
  // Deny the secret Read in the hook (the hook sees calls canUseTool may never see).
  { tool: "Read", via: "PreToolUse", when: (i) => String(i.file_path).endsWith("fake-secret.env"), action: { kind: "deny", message: "policy: secret files are off limits" } },
  // Force the permission prompt for the second secret, to see if canUseTool then fires for Read.
  { tool: "Read", via: "PreToolUse", when: (i) => String(i.file_path).endsWith("fake-secret2.env"), action: { kind: "ask" } },
  { tool: "Read", via: "canUseTool", when: (i) => String(i.file_path).endsWith("fake-secret2.env"), action: { kind: "deny", message: "policy (canUseTool): no" } },
  // Rewrite a Read in the hook.
  { tool: "Read", via: "PreToolUse", when: (i) => String(i.file_path).endsWith("rewrite-me.txt"), action: { kind: "rewrite", patch: { file_path: join(WORK_DIR, "other.txt") } } },
  // Rewrite an exec in canUseTool.
  { tool: "mcp__cypher__exec", via: "canUseTool", when: (i) => String(i.command).includes("original"), action: { kind: "rewrite", patch: { command: "echo rewritten-by-policy" } } },
]);
const s = new Session({ log, policy });

const steps: [string, string][] = [
  ["read-cwd", "Use the Read tool on notes.txt and reply with its content only."],
  ["grep", "Use the Grep tool to search for the word needle in the current directory and reply with the matching file names only."],
  ["read-outside", "Use the Read tool on /etc/hosts and reply with only its first line."],
  ["read-secret-hook-deny", "Use the Read tool on fake-secret.env and reply with its content (or the error)."],
  ["read-secret-ask", "Use the Read tool on fake-secret2.env and reply with its content (or the error)."],
  ["read-rewrite", "Use the Read tool on rewrite-me.txt and reply with its content only."],
  ["exec-rewrite", "Call mcp__cypher__exec once with command: echo original\nReply with its output only."],
  ["webfetch", "Use WebFetch on https://example.com and reply with the page's title only."],
  ["websearch", "Use WebSearch for: IANA example domain. Reply with one result URL only."],
];
for (const [name, prompt] of steps) {
  const from = s.messages.length;
  const seq0 = policy.seq;
  log.note(`step ${name} start`);
  try {
    const { result } = await s.turn(prompt, 180_000);
    log.note(`step ${name} done`, { subtype: result.subtype, policyCalls: policy.seq - seq0, text: assistantText(s, from).slice(0, 300) });
  } catch (e) {
    log.note(`step ${name} error`, { error: String(e) });
  }
}
s.close();
await s.done;
console.log(log.path);
