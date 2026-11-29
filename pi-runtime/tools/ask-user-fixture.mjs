// pi-ask-user 0.17.2 as Cypher's Pi ran it, recorded once (docs/design/commands.md §4, step 4):
// its model-facing registration and, for each scenario below, every dialog its `execute` opened
// on a Cypher-hosted Pi (RPC mode: `ctx.hasUI`, `ctx.ui.custom()` undefined, so its
// select()/input() fallback), every progress update and the result the model read. The shared
// `ask_user` (tools/ask-user.ts) is tested against this file on both adapters
// (tools/ask-user.test.mjs, tools/pi-registrations.staged.test.mjs), so dropping the package
// changed nothing the owner or the model sees.
//
//   <stage>/bin/node ask-user-fixture.mjs <stage with npm/node_modules/pi-ask-user> <out.json>
// (the stage of a Runtime up to 1.5.2.6, which still bundled pi-ask-user).
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

/** What each scenario asks with, and the answer each dialog stage gets (`null`: cancelled). */
export const SCENARIOS = [
  { name: "single select", params: { question: "Ship it?", options: ["yes", "no"] }, answers: ["yes"] },
  { name: "single select, option objects and odd keys", params: { question: "Colour?", context: "  for the logo  ", options: [{ title: "red", description: "warm" }, { label: "blue" }, 3, "", null] }, answers: ["blue"] },
  { name: "single select, no freeform", params: { question: "Pick", options: ["a", "b"], allowFreeform: false }, answers: ["b"] },
  { name: "freeform through the sentinel", params: { question: "Name?", options: ["Ada"] }, answers: ["✏️ Type custom response...", "  Grace  "] },
  { name: "freeform sentinel, blank answer", params: { question: "Name?", options: ["Ada"] }, answers: ["✏️ Type custom response...", "   "] },
  { name: "no options: a text answer", params: { question: "Why?", context: "ctx" }, answers: ["because"] },
  { name: "no options: cancelled", params: { question: "Why?" }, answers: [null] },
  { name: "multi-select", params: { question: "Which?", options: [{ title: "S", description: "small" }, { title: "L" }], allowMultiple: true }, answers: ["S, L"] },
  { name: "multi-select, empty selection", params: { question: "Which?", options: ["S", "L"], allowMultiple: true }, answers: [" , "] },
  { name: "multi-select with a comment", params: { question: "Which?", options: ["S", "L"], allowMultiple: true, allowComment: true }, answers: ["S", "  only small  "] },
  { name: "comment given", params: { question: "Ship?", options: ["yes", "no"], allowComment: true }, answers: ["yes", "today"] },
  { name: "comment skipped (blank)", params: { question: "Ship?", options: ["yes", "no"], allowComment: true }, answers: ["no", ""] },
  { name: "cancelled at the comment", params: { question: "Ship?", options: ["yes", "no"], allowComment: true }, answers: ["yes", null] },
  { name: "cancelled at the select", params: { question: "Ship?", options: ["yes", "no"] }, answers: [null] },
  { name: "timeout passed to the dialog", params: { question: "Ship?", options: ["yes"], timeout: 60000 }, answers: ["yes"] },
  {
    name: "batch with heading and comments",
    params: { question: "Two things", allowComment: true, questions: [{ question: "Colour?", context: "for the logo", options: ["red", { title: "blue", description: "calm" }] }, { question: "Size?", options: [{ title: "S" }, { title: "L" }], allowMultiple: true }] },
    answers: ["blue", "looks calm", "S, L", ""],
  },
  {
    name: "batch: a text question and a freeform pick",
    params: { questions: [{ question: "Why?", context: "c" }, { question: "Who?", options: ["me"], allowFreeform: true }] },
    answers: ["reasons", "✏️ Type custom response...", "them"],
  },
  { name: "batch cancelled midway", params: { questions: [{ question: "A?", options: ["1"] }, { question: "B?", options: ["2"] }] }, answers: ["1", null] },
  { name: "batch of one is refused", params: { questions: [{ question: "A?" }] }, answers: [] },
  { name: "batch of five is refused", params: { questions: [1, 2, 3, 4, 5].map((n) => ({ question: `Q${n}?` })) }, answers: [] },
  { name: "batch repeating a question is refused", params: { questions: [{ question: "Same?" }, { question: "same?" }] }, answers: [] },
  { name: "batch with only malformed options is refused", params: { questions: [{ question: "A?", options: [{}] }, { question: "B?" }] }, answers: [] },
  { name: "batch entry without a question is refused", params: { questions: [{ question: " " }, { question: "B?" }] }, answers: [] },
  { name: "only malformed options are refused", params: { question: "A?", options: [{ nope: 1 }] }, answers: [] },
  { name: "neither question nor questions", params: {}, answers: [] },
  { name: "no UI: the question as text", params: { question: "Ship?", context: "c", options: ["yes"], allowComment: true }, answers: [], hasUI: false },
  { name: "no UI: a batch as text", params: { question: "H", allowComment: true, questions: [{ question: "A?", context: "x\ny", options: ["1"], allowMultiple: true }, { question: "B?" }] }, answers: [], hasUI: false },
  { name: "aborted before asking", params: { question: "Ship?", options: ["yes"] }, answers: [], aborted: true },
  { name: "batch aborted before asking", params: { questions: [{ question: "A?" }, { question: "B?" }] }, answers: [], aborted: true },
];

/**
 * A Cypher-hosted Pi's `ctx` for one scenario: `select`/`input` record what they were asked and
 * answer from `answers`; `custom()` is undefined (RPC mode). `updates` collects `onUpdate`.
 */
export function scriptedContext(scenario) {
  const asked = [];
  const answers = [...scenario.answers];
  const next = () => (answers.length ? answers.shift() : null) ?? undefined;
  const opts = (options) => ({ signal: Boolean(options?.signal), ...(options?.timeout !== undefined ? { timeout: options.timeout > 0 ? "set" : options.timeout } : {}) });
  const ui = {
    async select(title, options, options2) {
      asked.push({ method: "select", title, options: [...options], ...opts(options2) });
      return next();
    },
    async input(title, placeholder, options) {
      asked.push({ method: "input", title, placeholder, ...opts(options) });
      return next();
    },
    async custom() {
      return undefined;
    },
    notify() {},
  };
  return { asked, ctx: { hasUI: scenario.hasUI ?? true, ui } };
}

/** Run one scenario through an `execute(id, params, signal, onUpdate, ctx)`. */
export async function runScenario(execute, scenario) {
  const { asked, ctx } = scriptedContext(scenario);
  const updates = [];
  const controller = new AbortController();
  if (scenario.aborted) controller.abort();
  let result;
  let error;
  try {
    const raw = await execute("call-1", structuredClone(scenario.params), controller.signal, (update) => updates.push(JSON.parse(JSON.stringify(update))), ctx);
    result = JSON.parse(JSON.stringify({ content: raw.content, details: raw.details }));
  } catch (caught) {
    error = caught instanceof Error ? caught.message : String(caught);
  }
  return { name: scenario.name, asked, updates, ...(error !== undefined ? { error } : { result }) };
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const [stage, out] = process.argv.slice(2).map((path) => resolve(path));
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const scratch = mkdtempSync(join(tmpdir(), "cypher-ask-user-fixture-"));
  const agentDir = join(scratch, "agent");
  mkdirSync(agentDir, { recursive: true });
  for (const key of Object.keys(process.env)) if (key.startsWith("PI_ASK_USER_") || key.startsWith("CYPHER_")) delete process.env[key];
  process.env.PI_CODING_AGENT_DIR = agentDir;
  const loaded = await loader.loadExtensions([join(stage, "npm", "node_modules", "pi-ask-user", "index.ts")], scratch);
  if (loaded.errors.length) throw new Error(JSON.stringify(loaded.errors));
  const definition = loaded.extensions[0].tools.get("ask_user").definition;
  const registration = {};
  for (const key of Object.keys(definition)) if (typeof definition[key] !== "function") registration[key] = definition[key];
  registration["parameters#json"] = JSON.stringify(definition.parameters);
  const runs = [];
  for (const scenario of SCENARIOS) runs.push(await runScenario(definition.execute.bind(definition), scenario));
  writeFileSync(out, `${JSON.stringify({ about: "pi-ask-user 0.17.2's ask_user on a Cypher-hosted Pi (tools/ask-user-fixture.mjs)", registration, keys: Object.keys(definition), runs }, null, 1)}\n`);
}
