// The Claude driver inside a staged Runtime (docs/design/runtimes.md §2, §6.1):
// - `node <stage>/claude-driver/main.mjs` loads from the bundle alone and prints `ready` with the
//   pinned SDK and CLI versions, then exits 0 on `close`;
// - the real SDK adapter (tools/sdk.ts with the bundle's zod and createSdkMcpServer) converts every
//   tool the Claude runtime offers — the checked tools, ask_user, the app-shipped bot and memory
//   descriptors — and the zod shapes accept and refuse what the JSON schemas do.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
for (const key of Object.keys(process.env)) if (key.startsWith("CYPHER_") && key !== "CYPHER_PI_RUNTIME_STAGE") delete process.env[key];
const here = dirname(fileURLToPath(import.meta.url));
const repo = join(here, "..", "..");
const fromStage = pathToFileURL(join(stage, "npm", "package.json")).href;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@earendil-works/pi-coding-agent") return { url: pathToFileURL(join(stage, "pi", "dist", "index.js")).href, shortCircuit: true };
    try {
      return next(specifier, context);
    } catch (error) {
      if (error?.code !== "ERR_MODULE_NOT_FOUND" || specifier.startsWith(".") || specifier.startsWith("/") || specifier.includes(":")) throw error;
      return next(specifier, { ...context, parentURL: fromStage });
    }
  },
});

test("staged driver: ready (wire 1.0, the bundle's SDK and CLI), close exits 0", async () => {
  const sdkManifest = JSON.parse(readFileSync(join(stage, "npm", "node_modules", "@anthropic-ai", "claude-agent-sdk", "package.json"), "utf8"));
  const child = spawn(join(stage, "bin", "node"), [join(stage, "claude-driver", "main.mjs")], { stdio: ["pipe", "pipe", "pipe"], env: { ...process.env, CYPHER_PI_RUNTIME_STAGE: "" } });
  let stdout = "";
  let stderr = "";
  child.stderr.on("data", (data) => (stderr += data));
  const first = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no ready in 20 s; stderr: ${stderr}`)), 20000);
    child.stdout.on("data", (data) => {
      stdout += data;
      if (stdout.includes("\n")) {
        clearTimeout(timer);
        resolve(stdout.split("\n")[0]);
      }
    });
    child.once("exit", (code) => reject(new Error(`exited ${code} before ready; stderr: ${stderr}`)));
  });
  const ready = JSON.parse(first);
  assert.deepEqual(ready, { type: "ready", wire: { major: 1, minor: 0 }, driver: "0.1.0", sdk: sdkManifest.version, cli: sdkManifest.claudeCodeVersion });
  assert.equal(ready.sdk, "0.3.321");
  child.stdin.write(`${JSON.stringify({ type: "close" })}\n`);
  const code = await new Promise((resolve) => child.once("exit", resolve));
  assert.equal(code, 0, stderr);
  assert.doesNotMatch(stderr, /MODULE_TYPELESS_PACKAGE_JSON.*claude-driver/);
});

test("staged SDK adapter: every Claude tool converts to zod and registers with createSdkMcpServer", async () => {
  const { createSdkMcpServer, tool } = await import("@anthropic-ai/claude-agent-sdk");
  const { z } = await import("zod");
  const { sdkServer, shapeOf } = await import("../tools/sdk.ts");
  const { checkedTools } = await import("../tools/checked-tools.ts");
  const { askUserTool } = await import("../tools/ask-user.ts");
  const bot = await import(pathToFileURL(join(repo, "crates", "harness", "src", "pi", "bot-tools.ts")).href);
  const memory = await import(pathToFileURL(join(repo, "crates", "harness", "src", "pi", "memory.ts")).href);
  const tools = [...checkedTools(), askUserTool(), ...bot.BOT_TOOL_DESCRIPTORS, ...memory.MEMORY_TOOL_DESCRIPTORS];
  const built = sdkServer({ createSdkMcpServer, tool, z }, tools, { chatFor: () => ({}) });
  assert.equal(built.server.type, "sdk");
  assert.equal(built.server.name, "cypher");
  for (const name of ["write", "edit", "ls", "grep", "bash", "request_permission", "ask_user", "memory"]) assert.ok(built.names.includes(`mcp__cypher__${name}`), name);
  for (const name of ["read", "find"]) assert.ok(!built.names.includes(`mcp__cypher__${name}`), `${name} stays Pi-only (D3)`);
  assert.ok(built.names.length >= 8 + bot.BOT_TOOL_DESCRIPTORS.length, `${built.names.length} tools`);
  assert.match(built.addendum, /mcp__cypher__bash/);
  // The shapes hold the schemas: bash's escalate, request_permission's capability literals.
  const bash = z.object(shapeOf(z, tools.find((item) => item.name === "bash").parameters));
  assert.ok(bash.safeParse({ command: "ls", escalate: { label: "a", reason: "b", patterns: [["git", "push"]] } }).success);
  assert.ok(!bash.safeParse({ escalate: { label: "a" } }).success);
  const permission = z.object(shapeOf(z, tools.find((item) => item.name === "request_permission").parameters));
  assert.ok(permission.safeParse({ capability: "write", paths: ["/x"], reason: "r" }).success);
  assert.ok(!permission.safeParse({ capability: "delete", paths: ["/x"], reason: "r" }).success);
});

test("staged SDK adapter: ask_user's schema reaches Claude Code exactly as the driver's own port sent it", async () => {
  // fixtures/claude-ask-user-mcp-schema.json is `z.toJSONSchema` of the step-3 driver's
  // `claude-driver/ask-user.ts` schema (anyOf-const enums); the shared definition writes Pi's
  // TypeBox bytes (`type: string` + `enum`), which zod turns into the same schema.
  const { z } = await import("zod");
  const { shapeOf } = await import("../tools/sdk.ts");
  const { ASK_USER_PARAMETERS } = await import("../tools/ask-user.ts");
  const before = readFileSync(join(repo, "pi-runtime", "tools", "fixtures", "claude-ask-user-mcp-schema.json"), "utf8").trim();
  assert.equal(JSON.stringify(z.toJSONSchema(z.object(shapeOf(z, ASK_USER_PARAMETERS)))), before);
});
