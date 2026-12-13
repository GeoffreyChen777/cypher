// The staged Runtime's Pi has the tool manager `piRipgrepFetch` loads (dist/utils/tools-manager.js, not in
// the package's exports: pinned here as the patches pin their anchors), and its `ensureTool("rg")` is what
// runs: with PI_OFFLINE set it reports Pi's own offline message and fetches nothing (no network here; the
// download itself is Pi's, seen live in docs/development/scan-and-todo-2.md).
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> node --test policy/ripgrep-fetch.staged.test.mjs
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { piRipgrepFetch } from "./discover.ts";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const agentDir = mkdtempSync(join(tmpdir(), "ripgrep-fetch-staged-"));
after(() => rmSync(agentDir, { recursive: true, force: true }));

test("the stage's Pi: ensureTool(\"rg\") through piRipgrepFetch, offline: Pi's message, nothing fetched", async () => {
  const fetch = piRipgrepFetch(join(stage, "pi"));
  assert.equal(typeof fetch, "function", "pi/dist/utils/tools-manager.js is in the stage");
  // Pi's tool manager reads these when it loads (its install dir) and when it runs.
  process.env.PI_CODING_AGENT_DIR = agentDir;
  process.env.PI_OFFLINE = "1";
  process.env.PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
  const written = [];
  const write = process.stderr.write.bind(process.stderr);
  process.stderr.write = (chunk, ...rest) => {
    written.push(String(chunk));
    return write(chunk, ...rest);
  };
  try {
    assert.equal(await fetch(), undefined);
  } finally {
    process.stderr.write = write;
  }
  assert.ok(written.some((line) => /cypher-permissions: ripgrep not found\. Offline mode enabled/.test(line)), written.join(""));
  assert.ok(!existsSync(join(agentDir, "bin", "rg")));
});
