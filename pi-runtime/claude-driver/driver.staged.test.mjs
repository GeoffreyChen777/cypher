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
  // The driver lives on stdin: a failed assertion below must not leave it running (it would hold this
  // file's event loop, so the suite never ends, and outlive the run as an orphan).
  const exited = new Promise((resolve) => child.once("exit", (code) => resolve(code)));
  let stdout = "";
  let stderr = "";
  child.stderr.on("data", (data) => (stderr += data));
  try {
    const first = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`no ready in 20 s; stderr: ${stderr}`)), 20000);
      child.stdout.on("data", (data) => {
        stdout += data;
        if (stdout.includes("\n")) {
          clearTimeout(timer);
          resolve(stdout.split("\n")[0]);
        }
      });
      exited.then((code) => {
        clearTimeout(timer);
        reject(new Error(`exited ${code} before ready; stderr: ${stderr}`));
      });
    });
    const ready = JSON.parse(first);
    assert.deepEqual(ready, { type: "ready", wire: { major: 1, minor: 0 }, driver: "0.1.0", sdk: sdkManifest.version, cli: sdkManifest.claudeCodeVersion });
    assert.equal(ready.sdk, JSON.parse(readFileSync(join(repo, "pi-runtime", "package.json"), "utf8")).dependencies["@anthropic-ai/claude-agent-sdk"], "the bundle's SDK is the one pi-runtime/package.json pins");
    child.stdin.write(`${JSON.stringify({ type: "close" })}\n`);
    const code = await exited;
    assert.equal(code, 0, stderr);
    assert.doesNotMatch(stderr, /MODULE_TYPELESS_PACKAGE_JSON.*claude-driver/);
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
      await exited;
    }
  }
});

test("staged SDK adapter: every Claude tool converts to zod and registers with createSdkMcpServer", async () => {
  const { createSdkMcpServer, tool } = await import("@anthropic-ai/claude-agent-sdk");
  const { z } = await import("zod");
  const { sdkServer, shapeOf } = await import("../tools/sdk.ts");
  const { checkedTools } = await import("../tools/checked-tools.ts");
  const { askUserTool } = await import("../tools/ask-user.ts");
  const bot = await import(pathToFileURL(join(repo, "crates", "harness", "src", "pi", "bot-tools.ts")).href);
  const memory = await import(pathToFileURL(join(repo, "crates", "harness", "src", "pi", "memory.ts")).href);
  const desktop = await import(pathToFileURL(join(repo, "crates", "harness", "src", "pi", "desktop-tools.ts")).href);
  const tools = [
    ...checkedTools(),
    askUserTool(),
    ...bot.BOT_TOOL_DESCRIPTORS,
    ...memory.MEMORY_TOOL_DESCRIPTORS,
    ...desktop.DESKTOP_TOOL_DESCRIPTORS,
  ];
  const built = sdkServer({ createSdkMcpServer, tool, z }, tools, { chatFor: () => ({}) });
  assert.equal(built.server.type, "sdk");
  assert.equal(built.server.name, "cypher");
  for (const name of [
    "write",
    "edit",
    "ls",
    "grep",
    "bash",
    "wait",
    "request_permission",
    "ask_user",
    "memory",
    "desktop_windows",
    "desktop_inspect_ui",
    "desktop_screenshot",
    "desktop_act",
  ]) {
    assert.ok(built.names.includes(`mcp__cypher__${name}`), name);
  }
  for (const name of ["read", "find"]) assert.ok(!built.names.includes(`mcp__cypher__${name}`), `${name} stays Pi-only (D3)`);
  assert.ok(built.names.length >= 12 + bot.BOT_TOOL_DESCRIPTORS.length, `${built.names.length} tools`);
  assert.match(built.addendum, /mcp__cypher__bash/);
  assert.match(built.addendum, /mcp__cypher__desktop_screenshot/);
  // The shapes hold the schemas: bash's escalate, request_permission's capability literals, and desktop tools' bounds/unions.
  const bash = z.object(shapeOf(z, tools.find((item) => item.name === "bash").parameters));
  assert.ok(bash.safeParse({ command: "ls", escalate: { label: "a", reason: "b", patterns: [["git", "push"]] } }).success);
  assert.ok(!bash.safeParse({ escalate: { label: "a" } }).success);
  const wait = z.object(shapeOf(z, tools.find((item) => item.name === "wait").parameters));
  assert.ok(wait.safeParse({ label: "PR #186 CI", command: "gh pr checks 186", until: "exit_zero", interval: 10, timeout: 600 }).success);
  assert.ok(wait.safeParse({ label: "cargo test", pid: 4242, log_path: "test.log" }).success);
  assert.ok(!wait.safeParse({ command: "ls" }).success, "label is required");
  assert.ok(!wait.safeParse({ label: "ci", interval: 1 }).success, "interval minimum 2");
  const permission = z.object(shapeOf(z, tools.find((item) => item.name === "request_permission").parameters));
  assert.ok(permission.safeParse({ capability: "write", paths: ["/x"], reason: "r" }).success);
  assert.ok(!permission.safeParse({ capability: "delete", paths: ["/x"], reason: "r" }).success);
  const shot = z.object(shapeOf(z, tools.find((item) => item.name === "desktop_screenshot").parameters));
  assert.ok(shot.safeParse({ windowId: 200, region: { x: 10, y: 20, width: 300, height: 200 }, format: "png", maxDimension: 1280 }).success);
  assert.ok(!shot.safeParse({ region: { x: 10, y: 20, width: 0, height: 200 } }).success, "width must be > 0");
  assert.ok(!shot.safeParse({ format: "bmp" }).success);
  const act = z.object(shapeOf(z, tools.find((item) => item.name === "desktop_act").parameters));
  const batch = { actions: [{ type: "ax_press", refId: "e1" }, { type: "ax_menu", path: ["Format", "Bulleted List"] }, { type: "type_text", text: "你好🚀\nhello", paste: false }, { type: "click", x: 10, y: 20, clicks: 2 }], coordinateSpace: "image", focusMode: "background", maxSettleMs: 1200, screenshotAfter: false, expectedGeneration: 7 };
  assert.deepEqual(act.parse(batch), batch);
  const visual = { action: { type: "click", x: 90, y: 180 }, expectedGeneration: 4503599627370495 };
  assert.deepEqual(act.parse(visual), visual, "keep native generation and omitted focusMode");
  // Preserve explicit true so the engine can reject it rather than silently typing.
  const unsupported = { action: { type: "type_text", text: "hello", paste: true }, focusMode: "foreground" };
  assert.deepEqual(act.parse(unsupported), unsupported);
  assert.ok(!act.safeParse({ actions: [{ type: "click", x: 10, y: 20, clicks: 5 }] }).success, "clicks capped at 3");
  assert.ok(!act.safeParse({ actions: [] }).success, "actions requires minItems 1");
  const wins = z.object(shapeOf(z, tools.find((item) => item.name === "desktop_windows").parameters));
  const open = { action: "open_app", appName: "Notes", observe: true, activate: false, focusMode: "background", waitMs: 3000 };
  assert.deepEqual(wins.parse(open), open);
  const focus = { action: "focus", windowId: 10, observe: false };
  assert.deepEqual(wins.parse(focus), focus);
  const delegated = z.object(shapeOf(z, desktop.DESKTOP_RUN_TOOL_DESCRIPTORS[0].parameters));
  const url = "https://fixture.cu22.test/";
  const page = { action: "open_browser", url };
  const draw = { target: "isolated_browser", expectedGeneration: 19, action: { type: "drag", fromX: 50, fromY: 150, toX: 250, toY: 150 } };
  const isolated = { browserUrl: url, goal: "draw on the isolated page" };
  assert.deepEqual(wins.parse(page), page);
  assert.deepEqual(act.parse(draw), draw);
  assert.deepEqual(delegated.parse(isolated), isolated);
  const task = { app: "Notes", goal: "inspect window", maxSteps: 3, backgroundOnly: true };
  assert.deepEqual(delegated.parse(task), task);
});

test("staged codemode: Cypher's codemode tool runs scripts in pi-codemode's real sandbox; nested calls take the host's check, then the tool", async () => {
  const { z } = await import("zod");
  const { shapeOf } = await import("../tools/sdk.ts");
  const codemode = await import("@earendil-works/pi-codemode");
  const { codemodeTool } = await import("../tools/codemode.ts");
  const echo = {
    name: "echo",
    label: "echo",
    description: "Echo the text back.",
    parameters: { type: "object", properties: { say: { type: "string" } }, required: ["say"] },
    async handler(args, { toolUseId }) {
      return { content: [{ type: "text", text: `${args.say} (${toolUseId})` }] };
    },
  };
  const shell = {
    name: "bash",
    label: "bash",
    description: "Run a command.",
    parameters: { type: "object", properties: { command: { type: "string" } }, required: ["command"] },
    pi: { outputSchema: { type: "object", properties: { output: { type: "string" }, exit_code: { type: "number" } }, required: ["output", "exit_code"] } },
    async handler(args) {
      return { content: [{ type: "text", text: "ignored" }], structuredContent: { output: `ran ${args.command}`, exit_code: 0 } };
    },
  };
  const entries = [];
  const checked = [];
  const tool = codemodeTool(codemode, {
    callable: () => [echo, shell],
    enabled: () => true,
    check: async (name, args, call) => {
      checked.push([name, call.toolUseId]);
      return args?.command === "rm -rf /" ? "Permission denied: not that." : undefined;
    },
    entries: () => entries,
    appendEntry: (type, data) => entries.push({ type: "custom", customType: type, data }),
  });
  assert.match(tool.description, /### `echo`/);
  assert.match(tool.description, /### `bash`[\s\S]*exit_code/);
  // The schema converts for the SDK adapter.
  assert.ok(z.object(shapeOf(z, tool.parameters)).safeParse({ code: "return 1" }).success);
  const reply = await tool.handler({ code: 'const [a, b] = await Promise.all([tools.echo({ say: "hi" }), tools.bash({ command: "ls" })]);\ntext(a);\nconsole.log(b.output);\nstore("k", b.exit_code);\nreturn ALL_TOOLS.map((t) => t.name).join(",");' }, { toolUseId: "toolu_s", chat: {} });
  assert.equal(reply.isError, undefined, JSON.stringify(reply));
  assert.match(reply.content[0].text, /^Script completed\nWall time \d+\.\d seconds\nOutput:\n$/);
  assert.equal(reply.content[1].text, "==> text 1/2 <==\nhi (toolu_s)\n==> text 2/2 <==\necho,bash\n<console_output>\nran ls\n</console_output>");
  assert.deepEqual(checked, [["echo", "toolu_s"], ["bash", "toolu_s"]]);
  assert.deepEqual(entries.map((entry) => entry.data), [{ set: { k: 0 }, delete: [] }]);
  const loaded = await tool.handler({ code: 'return load("k") + 1' }, { toolUseId: "toolu_l", chat: {} });
  assert.equal(loaded.content[1].text, "1");
  const refused = await tool.handler({ code: 'await tools.bash({ command: "rm -rf /" })' }, { toolUseId: "toolu_r", chat: {} });
  assert.equal(refused.isError, true);
  assert.match(refused.content.at(-1).text, /Permission denied: not that\.[\s\S]*bash \(error\)/);
  const broken = await tool.handler({ code: "// @options: {nope}\nreturn 1" }, { toolUseId: "toolu_b", chat: {} });
  assert.equal(broken.isError, true);
  assert.match(broken.content.at(-1).text, /The script did not start\./);
});

test("staged Pi read with the driver's tool context: a script's nested read gets the file (Pi checks model.input on every read)", async () => {
  const { createReadToolDefinition } = await import("@earendil-works/pi-coding-agent");
  const { piToolModel } = await import("./driver.ts");
  const { mkdtempSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const dir = mkdtempSync(join(tmpdir(), "driver-read-"));
  writeFileSync(join(dir, "notes.txt"), "alpha\nbeta\n");
  const read = createReadToolDefinition(dir);
  const context = { cwd: dir, model: piToolModel("claude-haiku-5-5") };
  const result = await read.execute("toolu_read", { path: "notes.txt" }, undefined, undefined, context);
  assert.match(result.content[0].text, /alpha\nbeta/);
  // The shape the driver sent before (no `input`) made Pi 1.5.2's read throw (`includes` of
  // undefined) on every file. Pi 1.6.0 moved the image check to the request, so since then that
  // shape reads too; the driver keeps sending `input`, which `bash` and the image check still use.
  const old = await read.execute("toolu_old", { path: "notes.txt" }, undefined, undefined, { cwd: dir, model: { provider: "claude-code", id: "claude-haiku-5-5" } });
  assert.match(old.content[0].text, /alpha\nbeta/);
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
