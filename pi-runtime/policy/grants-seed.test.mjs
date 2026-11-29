// A workspace chat's new topic starts with the chat grants the topic before it had
// (docs/design/workspace-segments.md §3.6): the engine passes them in CYPHER_PERMISSION_SEED and the
// permission extension imports them once, re-tagged with the new chat, into a session that has none.
import assert from "node:assert/strict";
import { test } from "node:test";

import { GRANT_ENTRY, GrantStore, REVOKE_ENTRY, seedGrants } from "./grants.ts";

const grant = (id, extra = {}) => ({
  id,
  capability: "write",
  paths: ["/work/app"],
  scope: "chat",
  approvedBy: "user",
  createdAt: "2026-11-28T00:00:00.000Z",
  chatId: "old-topic",
  ...extra,
});
const seed = JSON.stringify([grant("g1"), grant("g2", { scope: "once" }), { id: 3 }, "x"]);

test("a seed is imported re-tagged, only its valid chat grants", () => {
  const imported = seedGrants([], seed, "new-topic");
  assert.deepEqual(imported.map((g) => g.id), ["g1"]);
  assert.equal(imported[0].chatId, "new-topic");
  // The store restores them from the entries the import appended.
  const store = new GrantStore("new-topic");
  store.restore(imported.map((data) => ({ type: "custom", customType: GRANT_ENTRY, data })));
  assert.ok(store.findForFile("write", "/work/app/src/main.rs"));
});

test("a session with grants or revokes of its own takes no seed", () => {
  const own = [{ type: "custom", customType: GRANT_ENTRY, data: grant("mine", { chatId: "new-topic" }) }];
  assert.deepEqual(seedGrants(own, seed, "new-topic"), []);
  const revoked = [{ type: "custom", customType: REVOKE_ENTRY, data: { id: "g1", chatId: "new-topic" } }];
  assert.deepEqual(seedGrants(revoked, seed, "new-topic"), [], "imported once: a revoke stays revoked");
});

test("no seed, no chat, or an unreadable seed imports nothing", () => {
  assert.deepEqual(seedGrants([], undefined, "new-topic"), []);
  assert.deepEqual(seedGrants([], seed, undefined), []);
  assert.deepEqual(seedGrants([], "not json", "new-topic"), []);
  assert.deepEqual(seedGrants([], "{}", "new-topic"), []);
});
