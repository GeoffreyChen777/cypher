// The agy runtime's own module (runtime.ts) from the staged Runtime: it imports the bundled Pi
// (`@earendil-works/pi-coding-agent`), so it can't run in CI's runtime lane, which has no install.
// What Cypher offers an agy run (N5) and its judge with no reviewing model set up (A11).
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test pi-runtime/agy-driver/runtime.staged.test.mjs
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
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
const { agySubagents } = await import("./subagents.ts");
const scratch = mkdtempSync(join(tmpdir(), "agy-runtime-staged-"));
after(() => rmSync(scratch, { recursive: true, force: true }));
/** An engine connection that is never asked for anything: listing tools starts no child. */
const idleEngine = async () => ({ async call() { return {}; }, async *subscribe() {}, close() {} });

test("N5: the agy runtime's Cypher tools are request_permission, the goal tools, subagent and its messaging tools (+ the app's bot and memory tools); a child run gets the messaging channel only", async () => {
  const { agyTools } = await import("./runtime.ts");
  const config = { cwd: scratch };
  const fakeDriver = { deliver: () => true, chatHost: undefined };
  const parent = agySubagents({ agentDirs: () => [], write: () => {}, env: { CYPHER_CHAT_ID: "p" }, connect: idleEngine, messageRoot: join(scratch, "n5-list") });
  const names = (await agyTools(config, fakeDriver, parent)).map((tool) => tool.name);
  parent.closed();
  for (const name of ["bash", "wait", "request_permission", "goal_complete", "goal_blocked", "goal_wait", "subagent"]) assert.ok(names.includes(name), `${name} in ${names.join(",")}`);
  const child = agySubagents({ agentDirs: () => [], write: () => {}, env: { CYPHER_CHAT_ID: "c", PI_SUBAGENT_ROLE: "child" } });
  const childNames = (await agyTools(config, fakeDriver, child)).map((tool) => tool.name);
  assert.ok(!childNames.includes("subagent"), childNames.join(","));

  // Computer Use v1: desktopToolsModule loads DESKTOP_TOOL_DESCRIPTORS only when configured.
  const repo = join(import.meta.dirname, "..", "..");
  const desktopModule = join(repo, "crates", "harness", "src", "pi", "desktop-tools.ts");
  assert.ok(!names.includes("desktop_screenshot"), "absent when desktopToolsModule is unset");
  const withDesktop = (await agyTools({ cwd: scratch, desktopToolsModule: desktopModule })).map((tool) => tool.name);
  for (const name of ["desktop_windows", "desktop_inspect_ui", "desktop_screenshot", "desktop_act"]) {
    assert.ok(withDesktop.includes(name), `${name} loaded from desktopToolsModule`);
  }
});

test("staged isolated Chrome: Agy receives the same page, input and delegated selectors", async () => {
  const { agyTools } = await import("./runtime.ts");
  const desktopToolsModule = join(import.meta.dirname, "../../crates/harness/src/pi/desktop-tools.ts");
  const get = async (desktopMode) => Object.fromEntries(
    (await agyTools({ cwd: scratch, desktopToolsModule, desktopMode })).map((tool) => [tool.name, tool.parameters.properties]),
  );
  const direct = await get("direct");
  assert.ok(direct.desktop_windows.action.anyOf.some((v) => v.const === "open_browser"));
  assert.equal(direct.desktop_windows.url.maxLength, 200);
  assert.equal(direct.desktop_act.target.const, "isolated_browser");
  assert.match(direct.desktop_act.expectedGeneration.description, /Required ONLY for AX ref actions/);
  assert.equal(direct.desktop_act.system, undefined);
  const delegated = await get("run");
  assert.equal(delegated.desktop_run.browserUrl.maxLength, 200);
  assert.equal(delegated.desktop_run.backgroundOnly.type, "boolean");
  assert.equal(delegated.desktop_act, undefined);
});

test("A11: with no reviewing model set up, agy's judge says so (the policy's `none`), never a silent nothing read as an error", async () => {
  const { judge, NO_REVIEWING_MODEL } = await import("./runtime.ts");
  const signal = new AbortController().signal;
  await assert.rejects(judge("/nonexistent", () => scratch, () => undefined)("s", "p", signal), (error) => error.message === NO_REVIEWING_MODEL);
  await assert.rejects(judge("/nonexistent", () => scratch, () => "gemini-4-hydrogen")("s", "p", signal), /No reviewing model is set up .*not a provider\/model id/);
  assert.match(NO_REVIEWING_MODEL, /no (reviewing )?model/i, "core.ts NO_MODEL_FAILURE reads it as cause none");
});

test("item 6: request_permission only while permission control is on, as on Pi (permission-runtime-gaps)", async () => {
  const { writeFileSync, mkdirSync } = await import("node:fs");
  const agent = join(scratch, "agent-control");
  mkdirSync(agent, { recursive: true });
  const before = process.env.PI_CODING_AGENT_DIR;
  process.env.PI_CODING_AGENT_DIR = agent;
  try {
    const { agyTools } = await import("./runtime.ts");
    const { offeredCheckedTools } = await import("../tools/checked-tools.ts");
    const { default: cypherPermissions } = await import("../extensions/cypher-permissions.ts");
    const names = (tools) => tools.map((tool) => tool.name);
    writeFileSync(join(agent, "permissions.json"), JSON.stringify({ enabled: false }));
    assert.ok(!names(await agyTools({ cwd: scratch })).includes("request_permission"), "agy, control off");
    assert.ok(!names(offeredCheckedTools(false)).includes("request_permission"), "Claude's checked tools, control off");
    assert.ok(names(offeredCheckedTools(false)).includes("bash"));
    assert.ok(names(offeredCheckedTools(false)).includes("wait"));
    // Pi: with control off, built-in file/shell tools and request_permission stay unregistered,
    // while Cypher's own `wait` tool (no Pi built-in twin) still registers unchecked.
    const registered = [];
    cypherPermissions(new Proxy({}, { get: (_target, key) => (key === "registerTool" ? (tool) => registered.push(tool.name) : () => undefined) }));
    assert.deepEqual(registered, ["wait"]);
    writeFileSync(join(agent, "permissions.json"), JSON.stringify({ enabled: true }));
    assert.ok(names(await agyTools({ cwd: scratch })).includes("request_permission"), "agy, control on");
    assert.ok(names(offeredCheckedTools(true)).includes("request_permission"), "Claude's checked tools, control on");
  } finally {
    if (before === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = before;
  }
});

test("agyCodemodeTools returns read/ls/grep/find (absent from agyTools) and Pi's real read runs with agy-driver's piToolModel/factoryContext", async () => {
  const { writeFileSync } = await import("node:fs");
  const { createReadToolDefinition } = await import("@earendil-works/pi-coding-agent");
  const { AGY_CODEMODE_EXTRA_TOOLS, agyCodemodeTools, agyTools } = await import("./runtime.ts");
  const { piToolModel } = await import("./driver.ts");

  assert.deepEqual([...AGY_CODEMODE_EXTRA_TOOLS], ["read", "ls", "grep", "find"]);
  const extraNames = agyCodemodeTools().map((tool) => tool.name).sort();
  assert.deepEqual(extraNames, ["find", "grep", "ls", "read"]);
  const topNames = (await agyTools({ cwd: scratch })).map((tool) => tool.name);
  for (const name of extraNames) assert.ok(!topNames.includes(name), `${name} must not be in top-level agyTools: ${topNames.join(",")}`);

  // Pi's real read checks `ctx.model.input.includes("image")` on image files (since Pi 1.6.0;
  // text reads no longer touch `model.input`, while image reads still require `input`).
  const file = join(scratch, "staged-read.txt");
  writeFileSync(file, "alpha\nbeta\n");
  const png = join(scratch, "staged-read.png");
  writeFileSync(
    png,
    Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64"),
  );
  const read = createReadToolDefinition(scratch);
  const withModel = await read.execute("toolu_agy_read", { path: "staged-read.txt" }, undefined, undefined, { cwd: scratch, model: piToolModel("gemini-4-hydrogen") });
  assert.match(withModel.content[0].text, /alpha\nbeta/);
  const withoutModel = await read.execute("toolu_agy_read_nomodel", { path: "staged-read.txt" }, undefined, undefined, { cwd: scratch });
  assert.match(withoutModel.content[0].text, /alpha\nbeta/);
  const imageWithModel = await read.execute("toolu_agy_read_png", { path: "staged-read.png" }, undefined, undefined, { cwd: scratch, model: piToolModel("gemini-4-hydrogen") });
  assert.ok(imageWithModel.content.some((block) => block.type === "image"), JSON.stringify(imageWithModel.content));
  assert.equal(imageWithModel.details?.imageUnsupportedByModel, undefined);
  await assert.rejects(
    read.execute("toolu_agy_read_bad", { path: "staged-read.png" }, undefined, undefined, { cwd: scratch, model: { provider: "antigravity", id: "gemini-4-hydrogen" } }),
    /includes/,
  );
});
