// The memory tools as every runtime runs them (permission-runtime-gaps item 9): a call the engine refused or that
// failed is an error result (`isError`), with the engine's words or the tool's label and "failed:"; an answer is
// plain text. Needs no install: `typebox` is a stand-in, and the engine is a stub module (as bot-tools.test.mjs).
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

const TYPEBOX = `
export const Type = {
  Object: (properties, options = {}) => ({ type: "object", properties, ...options }),
  Optional: (schema) => schema,
  String: (options = {}) => ({ type: "string", ...options }),
  Integer: (options = {}) => ({ type: "integer", ...options }),
  Literal: (value) => ({ const: value }),
  Union: (anyOf, options = {}) => ({ anyOf, ...options }),
  Array: (items, options = {}) => ({ type: "array", items, ...options }),
};
`;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "typebox") return { url: `data:text/javascript,${encodeURIComponent(TYPEBOX)}`, shortCircuit: true };
    return next(specifier, context);
  },
});

const dir = mkdtempSync(join(tmpdir(), "cypher-memory-tools-"));
const client = join(dir, "engine-client.mjs");
writeFileSync(client, "export async function connectEngine() { return { call: (...args) => globalThis.memoryEngine(...args) }; }\n");
process.env.CYPHER_ENGINE_CLIENT_MODULE = client;
process.env.CYPHER_CHAT_ID = "chat-1";
process.env.CYPHER_MEMORY = "1";

const { default: extension, MEMORY_TOOL_DESCRIPTORS } = await import("./memory.ts");
const tools = new Map();
extension({ registerTool: (tool) => tools.set(tool.name, tool) });

const call = (name, args) => tools.get(name).execute("call-1", args);

test("an answer is plain text; the engine's refusal is an error result with its words", async () => {
  globalThis.memoryEngine = async (method, params) => {
    assert.equal(method, "MemoryTool");
    return params.args.path === "/project/missing.md" ? { text: "No such file: /project/missing.md", isError: true } : { text: "# Project memory" };
  };
  assert.deepEqual(await call("memory", { command: "view", path: "/project/MEMORY.md" }), { content: [{ type: "text", text: "# Project memory" }], details: undefined });
  const refused = await call("memory", { command: "view", path: "/project/missing.md" });
  assert.equal(refused.isError, true);
  assert.equal(refused.content[0].text, "No such file: /project/missing.md");
});

test("a call that fails is an error result naming the tool, on every tool and through the shared descriptors", async () => {
  globalThis.memoryEngine = async () => {
    throw new Error("Engine IPC closed");
  };
  for (const [name, args] of [["memory", { command: "view", path: "/" }], ["search_history", { query: "x" }], ["read_history", { session_id: "s" }]]) {
    const failed = await call(name, args);
    assert.equal(failed.isError, true, name);
    assert.match(failed.content[0].text, /failed: Engine IPC closed$/, name);
  }
  // The Claude and Antigravity drivers run the same descriptors (`MEMORY_TOOL_DESCRIPTORS`).
  const descriptor = MEMORY_TOOL_DESCRIPTORS.find((tool) => tool.name === "memory");
  assert.equal((await descriptor.handler({ command: "view", path: "/" }, { toolUseId: "c" })).isError, true);
});
