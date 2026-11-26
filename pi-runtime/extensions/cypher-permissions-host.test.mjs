// The permission library (pi-runtime/policy/) is runtime-neutral: it reaches
// its host only through policy/host.ts (`ChatHost`, `RequestHost`), so the Pi
// extension and the Claude driver can both host it (docs/design/runtimes.md §5.1).
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Permissions } from "../policy/core.ts";

const policy = join(dirname(fileURLToPath(import.meta.url)), "..", "policy");

test("host: no library module imports a runtime's own packages", () => {
  const offenders = [];
  for (const name of readdirSync(policy).filter((file) => file.endsWith(".ts"))) {
    const text = readFileSync(join(policy, name), "utf8");
    for (const match of text.matchAll(/^\s*(?:import|export)\b[^;]*?from\s+["']([^"']+)["']/gms)) {
      const specifier = match[1];
      if (specifier.startsWith("./") || specifier.startsWith("node:")) continue;
      offenders.push(`${name}: ${specifier}`);
    }
    for (const match of text.matchAll(/\bimport\(\s*["']([@\w./:-]+)["']\s*\)/g)) {
      if (!match[1].startsWith("./") && !match[1].startsWith("node:")) offenders.push(`${name}: import(${match[1]})`);
    }
  }
  assert.deepEqual(offenders, []);
});

test("host: useHost routes the chat's entries, transcript, owner words and level through the ChatHost", async () => {
  const scratch = mkdtempSync(join(tmpdir(), "cypher-policy-host-"));
  try {
    const permissions = new Permissions({ agentDir: join(scratch, "agent"), chatId: "chat-host", cwd: scratch, home: scratch, landstrip: { available: true, binary: "/nonexistent/landstrip" } });
    const entries = [];
    const transcript = [{ type: "message", message: { role: "user", content: "hi" } }];
    permissions.useHost({
      appendEntry: (type, data) => entries.push({ type, data }),
      transcript: () => transcript,
      ownerWordsNow: async () => ({ messages: [{ text: "now", source: "typed" }], agentWritten: false }),
      levelNow: async () => "workspace-write",
    });
    permissions.appendEntry("x.test", { a: 1 });
    assert.deepEqual(entries, [{ type: "x.test", data: { a: 1 } }]);
    assert.equal(permissions.transcript(), transcript);
    assert.equal((await permissions.ownerWordsNow()).messages[0].text, "now");
    assert.equal(await permissions.levelNow(), "workspace-write");
    // A host without the engine's live views leaves them unset (the words and level the chat started with stand).
    const bare = new Permissions({ agentDir: join(scratch, "agent"), chatId: "chat-bare", cwd: scratch, home: scratch, landstrip: { available: true, binary: "/nonexistent/landstrip" } });
    bare.useHost({ appendEntry() {}, transcript: () => [] });
    assert.equal(bare.ownerWordsNow, undefined);
    assert.equal(bare.levelNow, undefined);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});
