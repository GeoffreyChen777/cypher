// The shape of protocol/vectors/permission-card-v1.json (docs/design/permission-card.md §9): every
// row is well formed, its rendered lines are its card's text flattened by the one render rule, and the
// card rides the existing `cypher-permission:` line without changing the question a client reads.
// The producer (pi-runtime/policy/card.ts) builds each row's card from its facts, and both hosts
// carry it beside today's question; the consumer tests (desktop, iOS) come with step 3.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { ClaudePolicy, permissionPrompt } from "../claude-driver/claude-host.ts";
import { cardLanguage, CATEGORIES as CARD_CATEGORIES, permissionCard, toolCardRow, toolTargets, urlHosts } from "../policy/card.ts";
import { promptLine } from "../policy/core.ts";
import { DANGER } from "../policy/packs.ts";
import { categoryOf } from "../policy/risk.ts";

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
  // A Quick chat's project is its scratch folder (policy/scratch.ts): the same set, named "this chat".
  ["Always in this chat", "Once", "Deny", "Deny and stop"],
  // A Workspace chat's project is its bot folder (policy/scratch.ts): named by the workspace or "this workspace".
  ["Always in this workspace", "Once", "Deny", "Deny and stop"],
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
      assert.ok(text.heading && text.bodyLabel, `${where}: heading and body label`);
      for (const section of ["title", "why", "fold"]) segments(text[section], `${where} ${section}`);
      assert.ok(Array.isArray(text.relation) && Array.isArray(text.more));
      text.relation.forEach((line, at) => segments(line, `${where} relation ${at}`));
      text.more.forEach((line, at) => segments(line, `${where} more ${at}`));
      // The formal layout: five fixed fields, each opening with its label; the required line opens with its label too.
      assert.equal(text.relation.length, 5, `${where}: the five fixed fields`);
      for (const line of [...text.relation, ...text.more, text.why]) assert.equal(line[0].label, true, `${where}: a row opens with its label`);
      assert.ok(!text.title.some((segment) => segment.label || segment.mark), `${where}: the title has no labels or marks`);
      // No full path in the title, and the details body's command or path appears nowhere above the fold.
      assert.ok(!flatten(text.title).includes("/Users/") && !flatten(text.title).includes("~/"), `${where}: no full path in the title`);
      const body = flatten(card.details.body).replace(/[[\]]/g, "");
      if (body.length > 24) for (const line of [text.title, ...text.relation, text.why]) assert.ok(!flatten(line).includes(body), `${where}: the full ${text.bodyLabel} appears once`);
      // Formal wording: none of the colloquial phrases the old card used.
      const all = [text.title, ...text.relation, text.why, ...text.more].map(flatten).join("\n");
      for (const phrase of ["为了", "允许后", "it wants to", "you decide", "由你决定", "so you decide"]) assert.ok(!all.includes(phrase), `${where}: no "${phrase}"`);
      const lines = row.lines[lang];
      // The header is one line, "<heading> · <category>" (permission-card-3): no dot, no coloured text; the
      // tone only picks the header icon.
      const want = {
        heading: text.heading,
        category: text.risk,
        header: `${text.heading} · ${text.risk}`,
        tone: card.floor ? "warning" : "neutral",
        title: flatten(text.title),
        relation: text.relation.map(flatten),
        why: flatten(text.why),
        fold: flatten(text.fold),
        bodyLabel: text.bodyLabel,
        details: flatten(card.details.body),
        more: text.more.map(flatten),
        ...(card.details.change ? { change: card.details.change } : {}),
      };
      assert.deepEqual(lines, want, `${where}: lines are the card's text by the render rule`);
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

test("permission-card vectors: the policy's card.ts builds every row's card from its facts", () => {
  let built = 0;
  for (const row of vectors.cases) {
    if (!row.facts) continue;
    assert.deepEqual(permissionCard(row.facts), row.permission.card, row.name);
    // A tool request's row is the tool table's, filled from the input; its targets the table's host.
    if (row.facts.toolRow) {
      assert.deepEqual(toolCardRow(row.facts.tool, row.facts.toolInput), row.facts.toolRow, `${row.name}: tool row`);
      assert.deepEqual(toolTargets(row.facts.tool, row.facts.toolInput), row.facts.targets, `${row.name}: tool targets`);
    }
    built++;
  }
  assert.equal(built, vectors.cases.filter((row) => row.permission.card).length);
});

// The title each ask site hands its host: today's question, then the mark line `promptLine` writes.
const titleOf = (row) => `${row.question}${promptLine(row.permission.kind, row.permission.toolCallId, row.facts ? permissionCard(row.facts) : undefined)}`;

test("permission-card vectors: on Pi the title passes as written; the harness strips the line and keeps the card (wire.rs permission_prompt)", () => {
  for (const row of vectors.cases) {
    const title = titleOf(row);
    assert.equal(title.split("\n").filter((line) => line.startsWith("cypher-permission: ")).length, 1, `${row.name}: one mark line`);
    // Pi's adapter hands `ctx.ui.select` the title unchanged (extensions/cypher-permissions.ts `piRequestHost`);
    // what the harness reads of it is this module's twin of wire.rs (crates/harness/src/pi/tests.rs reads the same rows).
    const { text, permission } = permissionPrompt(title);
    assert.equal(text, row.question, `${row.name}: byte-identical question`);
    assert.deepEqual(permission, row.permission, `${row.name}: kind, call and card`);
  }
});

test("permission-card vectors: on Claude the policyAsk question is today's, with the card on its permission", async () => {
  for (const row of vectors.cases) {
    const asked = [];
    const policy = new ClaudePolicy({
      cwd: "/tmp",
      permissions: () => ({ setTurn() {} }),
      ask: async (question, toolUseId) => {
        asked.push({ question, toolUseId });
        return [row.options[0]];
      },
      branch: () => [],
    });
    const host = policy.request(undefined, "toolu_1");
    const picked = await host.ui.select(titleOf(row), row.options, {});
    assert.equal(picked, row.options[0]);
    const [{ question, toolUseId }] = asked;
    assert.equal(toolUseId, "toolu_1");
    assert.equal(question.question, row.question, `${row.name}: byte-identical question`);
    assert.equal(question.header, row.question.split("\n")[0]);
    assert.deepEqual(question.options, row.options, `${row.name}: byte-identical options`);
    assert.deepEqual(question.permission, row.permission, `${row.name}: kind, call and card`);
    // The frame the driver writes is JSON: the card survives it whole.
    assert.deepEqual(JSON.parse(JSON.stringify(question)).permission, row.permission);
  }
});

test("permission card: the language follows the owner's latest words (design §5.6)", () => {
  assert.equal(cardLanguage([{ text: "pr 给main 没问题合并" }]), "zh");
  assert.equal(cardLanguage([{ text: "Publish the HTML page as an artifact, then delete it again" }]), "en");
  assert.equal(cardLanguage(undefined), "en");
  assert.equal(cardLanguage([]), "en");
  assert.equal(cardLanguage([{ text: "好" }]), "en", "one Han character is not enough");
  assert.equal(cardLanguage([{ text: "修好同步问题" }, { text: "ok ship it" }]), "en", "the latest words decide");
  assert.equal(cardLanguage([{ text: "跑一遍 step 5 的 live checklist" }]), "zh", "more Han characters than Latin words");
});

test("permission card: every danger the packs name reads as a category (risk.ts KIND_CATEGORIES)", () => {
  const missing = [...new Set(DANGER.map((entry) => entry.kind))].filter((kind) => !(categoryOf(kind) in CARD_CATEGORIES));
  assert.deepEqual(missing, []);
  // The design's seed phrasings (§4.2 rule 2).
  for (const [kind, category] of [
    ["deletes files outside the project folders (/x)", "deletes-outside"],
    ["moves files outside the project folders (/x)", "deletes-outside"],
    ["force-pushes or deletes a remote branch", "deletes-remote"],
    ["sends data to a server", "leaves-machine"],
    ["changes a pull request other people see", "leaves-machine"],
    ["publishes to main", "leaves-machine"],
    ["reads a secret (~/.ssh/id_ed25519)", "sensitive-read"],
    ["writes a secret (.env)", "sensitive-write"],
    ["changes the installed Cypher app or its data (~/.cypher/x)", "cypher-data"],
    ["changes how this machine runs", "machine-setup"],
    ["downloads code and runs it", "machine-setup"],
    ["a command line rules can't read", "unreadable"],
    ["runs code known only when it runs (from its input)", "unreadable"],
    ["stops processes this chat did not start", "other-task"],
    ["removes a worktree outside this chat's workspace (/x)", "other-task"],
    ["sends a secret off this machine (@.env) through curl", "leaves-machine"],
    ["changes the permission system itself (/x/permissions.json)", "permission-system"],
  ]) assert.equal(categoryOf(kind), category, kind);
});

test("permission card: a tool's hosts come from its row, else the URLs in its input", () => {
  assert.deepEqual(urlHosts(["curl", "-fsS", "https://Edge.Example.app:8443/x?y", "git@github.com:a/b", "s3://bucket/key", "https://user@host.test/p"]), ["edge.example.app", "bucket", "host.test"]);
  assert.deepEqual(toolTargets("mcp__x__fetch", { url: "https://a.test/x", other: 3 }), [{ kind: "host", value: "a.test", action: "use", mark: "outside-host" }]);
  assert.deepEqual(toolTargets("Artifact", { file_path: "/tmp/a.html" }), [{ kind: "host", value: "claude.ai", action: "publish", mark: "outside-host" }]);
  assert.deepEqual(toolCardRow("Artifact", { file_path: "/tmp/a.html" }).en, "Publish `a.html` on claude.ai", "a path reads by its name; the full path is in Details");
  const mcp = toolCardRow("mcp__github__create_issue", {});
  assert.equal(mcp.category, "uses-tool");
  assert.equal(permissionCard({ kind: "tool", tool: "mcp__github__create_issue", toolInput: {}, toolRow: mcp }).text.en.title.map((s) => (s.code ? `\`${s.text}\`` : s.text)).join(""), "Use external tool `mcp__github__create_issue`");
});
