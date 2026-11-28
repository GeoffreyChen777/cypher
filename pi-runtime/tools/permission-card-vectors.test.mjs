// The shape of protocol/vectors/permission-card-v1.json (docs/design/permission-card.md §9): every
// row is well formed, its rendered lines are its card's text flattened by the one render rule, and the
// card rides the existing `cypher-permission:` line without changing the question a client reads.
// The producer test (pi-runtime/policy/card.ts builds each row's card from its facts) and the
// consumer tests (desktop, iOS) come with steps 2 and 3.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { permissionPrompt } from "../claude-driver/claude-host.ts";

const vectors = JSON.parse(readFileSync(new URL("../../protocol/vectors/permission-card-v1.json", import.meta.url), "utf8"));

// docs/design/permission-card.md §4 (categories), §3 (marks, floor rows, matches, scopes).
const CATEGORIES = ["leaves-machine", "new-site", "deletes-outside", "deletes-remote", "deletes", "permission-system", "sensitive-read", "sensitive-write", "outside-read", "outside-write", "runs-later", "cypher-data", "machine-setup", "other-task", "unreadable", "outside-sandbox", "uses-tool"];
const MARKS = ["sensitive", "outside-host", "outside-path", "permission-system", "other-task", "remote"];
const FLOORS = ["secret-off-machine", "permission-system", "owner-rule", "owner-denied", "other-task"];
const REVIEWS = ["asked", "unavailable", "paused"];
const MATCHES = ["covered", "not-mentioned", "unknown"];
const SCOPES = ["project", "task", "chat", "always"];
const KINDS = ["escalate", "access", "network", "tool"];
// Today's option sets (pi-runtime/policy/core.ts `elevate`, `requestCommand`, `askAtFullAccess`): the card changes none.
const OPTION_SETS = [
  ["Run once", "Deny", "Deny and stop"],
  ["Allow for this task", "Deny", "Deny and stop"],
  ["Always in cypher", "Once", "Deny", "Deny and stop"],
  ["Allow once", "Allow for this chat", "Deny", "Deny and stop"],
  ["Allow once", "Allow for this chat", "Always allow", "Deny", "Deny and stop"],
  ["Allow for this command", "Allow for this chat", "Always allow", "Deny", "Deny and stop"],
  ["Allow once", "Deny", "Deny and stop"],
];

function segments(list, where) {
  assert.ok(Array.isArray(list) && list.length > 0, `${where}: segments`);
  for (const segment of list) {
    assert.equal(typeof segment.text, "string", `${where}: text`);
    assert.ok(segment.text.length > 0, `${where}: empty segment`);
    for (const key of Object.keys(segment)) assert.ok(["text", "code", "label", "mark"].includes(key), `${where}: unknown key ${key}`);
    if ("code" in segment) assert.equal(segment.code, true, `${where}: code is only ever true`);
    if ("label" in segment) assert.equal(segment.label, true, `${where}: label is only ever true`);
    if ("mark" in segment) assert.ok(MARKS.includes(segment.mark), `${where}: mark ${segment.mark}`);
  }
}

/** The render rule's text form (§6): code in backticks, marked spans in brackets, labels as they read. */
function flatten(list) {
  return list.map((segment) => (segment.code ? `\`${segment.text}\`` : segment.mark ? `[${segment.text}]` : segment.text)).join("");
}

test("permission-card vectors: every row is well formed", () => {
  assert.equal(vectors.version, 1);
  assert.ok(vectors.cases.length >= 10);
  const names = new Set();
  for (const row of vectors.cases) {
    assert.ok(row.name && !names.has(row.name), `unique name: ${row.name}`);
    names.add(row.name);
    assert.ok(row.source && "audit" in row.source && "line" in row.source && "time" in row.source && row.source.note, `${row.name}: source`);
    assert.equal(typeof row.question, "string");
    assert.ok(!row.question.includes("cypher-permission:"), `${row.name}: the question is what clients read, without the mark line`);
    assert.ok(OPTION_SETS.some((set) => JSON.stringify(set) === JSON.stringify(row.options)), `${row.name}: options are one of today's sets`);
    assert.ok(KINDS.includes(row.permission.kind), `${row.name}: kind`);
    const card = row.permission.card;
    if (!card) {
      assert.ok(row.fallback, `${row.name}: a row without a card says how today's parse reads it`);
      assert.equal(row.question.split("\n\nContext:\n")[0], row.fallback.question);
      continue;
    }
    assert.equal(row.fallback, undefined, `${row.name}: a card row has no fallback`);
    assert.ok(row.facts && KINDS.includes(row.facts.kind), `${row.name}: facts`);
    assert.equal(card.version, 1);
    assert.ok(["en", "zh"].includes(card.lang), `${row.name}: lang`);
    assert.ok(CATEGORIES.includes(card.category), `${row.name}: category ${card.category}`);
    if ("floor" in card) assert.ok(FLOORS.includes(card.floor), `${row.name}: floor`);
    if ("review" in card) assert.ok(REVIEWS.includes(card.review), `${row.name}: review`);
    if ("owner" in card) assert.ok(MATCHES.includes(card.owner.match) && card.owner.quote, `${row.name}: owner`);
    if ("lasting" in card) {
      assert.ok(SCOPES.includes(card.lasting.scope), `${row.name}: lasting scope`);
      assert.ok(row.options.includes(card.lasting.option), `${row.name}: the lasting option is one of the buttons`);
      assert.ok(card.lasting.patterns.length > 0);
    }
    for (const target of card.targets) {
      assert.ok(target.kind && target.value, `${row.name}: target`);
      if (target.mark) assert.ok(MARKS.includes(target.mark), `${row.name}: target mark`);
    }
    segments(card.details.body, `${row.name} details`);
    for (const lang of ["en", "zh"]) {
      const text = card.text[lang];
      const where = `${row.name} ${lang}`;
      assert.ok(text.risk, `${where}: risk`);
      for (const section of ["title", "why", "fold"]) segments(text[section], `${where} ${section}`);
      assert.ok(Array.isArray(text.relation));
      text.relation.forEach((line, at) => segments(line, `${where} relation ${at}`));
      assert.equal(text.why[0].label, true, `${where}: why opens with its label`);
      assert.ok(!text.title.some((segment) => segment.label || segment.mark), `${where}: the title has no labels or marks`);
      const lines = row.lines[lang];
      assert.deepEqual(
        lines,
        {
          risk: `● ${text.risk}`,
          tone: card.floor ? "warning" : "neutral",
          title: flatten(text.title),
          why: flatten(text.why),
          relation: text.relation.map(flatten),
          fold: flatten(text.fold),
          details: flatten(card.details.body),
        },
        `${where}: lines are the card's text by the render rule`,
      );
    }
    // The details are the command, paths or input as the request has them, only marked.
    assert.ok(card.details.body.every((segment) => !segment.code && !segment.label));
  }
});

test("permission-card vectors: the card rides the mark line and leaves the question as it is", () => {
  for (const row of vectors.cases) {
    const line = JSON.stringify(row.permission);
    assert.ok(!line.includes("\n"), `${row.name}: one line`);
    const { text, permission } = permissionPrompt(`${row.question}\ncypher-permission: ${line}`);
    assert.equal(text, row.question, `${row.name}: byte-identical question`);
    assert.deepEqual(permission, row.permission, `${row.name}: the card arrives whole`);
  }
});
