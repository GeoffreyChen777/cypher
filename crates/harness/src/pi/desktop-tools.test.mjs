// Computer Use v1 tools as Pi, Claude, and Antigravity run them:
// - Schema & guidance contract for desktop_windows, desktop_inspect_ui,
//   desktop_screenshot, and desktop_act (matching crates/engine/src/computer_use/tools.rs).
// - RPC forwarding to Engine `DesktopTool` with `{ chatId, tool, args, toolCallId }` + AbortSignal.
// - Full preservation of BOTH `{ type: "text", text }` and `{ type: "image", data, mimeType }`
//   content blocks plus `isError`.
// - Pi extension env + AsyncLocalStorage session gating and `lockedTools` filtering.
//
// Needs no install: `typebox` is a stand-in producing the same JSON Schema shapes,
// and `engine-client.mjs` is a stub module (mirroring bot-tools.test.mjs / memory.test.mjs).
import assert from "node:assert/strict";
import { AsyncLocalStorage } from "node:async_hooks";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

const TYPEBOX = `
const OPTIONAL = Symbol.for("desktop-tools.test.optional");
const required = (properties) => Object.keys(properties).filter((key) => !properties[key][OPTIONAL]);
export const Type = {
  Object: (properties, options = {}) => ({ type: "object", properties, required: required(properties), ...options }),
  Optional: (schema) => ({ ...schema, [OPTIONAL]: true }),
  String: (options = {}) => ({ type: "string", ...options }),
  Number: (options = {}) => ({ type: "number", ...options }),
  Integer: (options = {}) => ({ type: "integer", ...options }),
  Boolean: (options = {}) => ({ type: "boolean", ...options }),
  Literal: (value) => ({ const: value }),
  Union: (anyOf, options = {}) => ({ anyOf, ...options }),
  Array: (items, options = {}) => ({ type: "array", items, ...options }),
};
`;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "typebox") {
      return { url: `data:text/javascript,${encodeURIComponent(TYPEBOX)}`, shortCircuit: true };
    }
    return next(specifier, context);
  },
});

const dir = mkdtempSync(join(tmpdir(), "cypher-desktop-tools-"));
after(() => rmSync(dir, { recursive: true, force: true }));

const client = join(dir, "engine-client.mjs");
writeFileSync(
  client,
  `export async function connectEngine(opts) {
  globalThis.desktopConnects?.push(opts);
  return {
    call: (...args) => globalThis.desktopEngine(...args),
    close: () => globalThis.desktopCloses?.push(opts),
  };
}
`,
);
process.env.CYPHER_ENGINE_CLIENT_MODULE = client;
process.env.CYPHER_CHAT_ID = "chat-desktop";
process.env.CYPHER_DESKTOP_CONTROL = "1";

const {
  default: extension,
  DESKTOP_CONTROL_PROMPT,
  DESKTOP_TOOL_DESCRIPTORS,
} = await import("./desktop-tools.ts");

const SAMPLE_PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

function registerWithEnv(envPatch) {
  const prev = {};
  for (const [k, v] of Object.entries(envPatch)) {
    prev[k] = process.env[k];
    if (v === undefined) delete process.env[k];
    else process.env[k] = v;
  }
  const registered = new Map();
  try {
    extension({ registerTool: (tool) => registered.set(tool.name, tool) });
  } finally {
    for (const [k, v] of Object.entries(prev)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
  return registered;
}

test("DESKTOP_TOOL_DESCRIPTORS exports all 4 model-only tools with M2a-matching schemas and guidance", () => {
  const names = DESKTOP_TOOL_DESCRIPTORS.map((t) => t.name);
  assert.deepEqual(names, [
    "desktop_windows",
    "desktop_inspect_ui",
    "desktop_screenshot",
    "desktop_act",
  ]);
  for (const tool of DESKTOP_TOOL_DESCRIPTORS) {
    assert.equal(tool.exposure, "model-only", `${tool.name} must stay model-only`);
    assert.ok(tool.label.length > 0, `${tool.name} label`);
    assert.ok(tool.description.length > 0, `${tool.name} description`);
    assert.ok(tool.promptSnippet && tool.promptSnippet.length > 0, `${tool.name} promptSnippet`);
    assert.ok(Array.isArray(tool.promptGuidelines) && tool.promptGuidelines.length > 0, `${tool.name} guidelines`);
  }

  // Prompt guidance mentions open_app, batching, Smart Settle, auto post-action screenshot,
  // clickWarning, default image coords, inspect/windows, region zoom, and Esc abort.
  assert.match(DESKTOP_CONTROL_PROMPT, /desktop_windows.*desktop_inspect_ui/);
  assert.match(DESKTOP_CONTROL_PROMPT, /open_app/);
  assert.match(DESKTOP_CONTROL_PROMPT, /screenshotAfter/);
  assert.match(DESKTOP_CONTROL_PROMPT, /maxSettleMs/);
  assert.match(DESKTOP_CONTROL_PROMPT, /clickWarning/);
  assert.match(DESKTOP_CONTROL_PROMPT, /coordinateSpace.*"image"/);
  assert.match(DESKTOP_CONTROL_PROMPT, /region/);
  assert.match(DESKTOP_CONTROL_PROMPT, /desktop_act/);
  assert.match(DESKTOP_CONTROL_PROMPT, /Esc/);

  // Verify schema keys match crates/engine/src/computer_use/tools.rs verbatim.
  const byName = Object.fromEntries(DESKTOP_TOOL_DESCRIPTORS.map((t) => [t.name, t.parameters]));
  assert.deepEqual(Object.keys(byName.desktop_windows.properties).sort(), [
    "action",
    "appName",
    "bundleId",
    "windowId",
  ]);
  assert.deepEqual(
    byName.desktop_windows.properties.action.anyOf.map((v) => v.const),
    ["list", "focus", "open_app"],
  );
  assert.deepEqual(Object.keys(byName.desktop_inspect_ui.properties).sort(), [
    "includeNonInteractive",
    "maxDepth",
    "maxNodes",
    "maxRefs",
    "verbose",
    "windowId",
  ]);
  assert.deepEqual(Object.keys(byName.desktop_screenshot.properties).sort(), [
    "displayId",
    "format",
    "includeCursor",
    "jpegQuality",
    "maxDimension",
    "region",
    "windowId",
  ]);
  assert.deepEqual(Object.keys(byName.desktop_screenshot.properties.region.properties).sort(), [
    "height",
    "width",
    "x",
    "y",
  ]);
  assert.deepEqual(Object.keys(byName.desktop_act.properties).sort(), [
    "action",
    "actions",
    "coordinateSpace",
    "expectedGeneration",
    "maxSettleMs",
    "screenshotAfter",
    "settleMs",
  ]);
  assert.equal(byName.desktop_act.properties.settleMs.maximum, 5000);
  assert.equal(byName.desktop_act.properties.maxSettleMs.maximum, 5000);

  // Flat DesktopActionSchema keeps a single object schema with all 9 action types and passthrough aliases.
  const actionItem = byName.desktop_act.properties.actions.items;
  assert.equal(actionItem.type, "object");
  assert.equal(actionItem.additionalProperties, true);
  assert.deepEqual(actionItem.required, ["type"]);
  const actionTypes = actionItem.properties.type.anyOf.map((variant) => variant.const);
  assert.deepEqual(actionTypes, [
    "ax_press",
    "ax_set_value",
    "click",
    "move_mouse",
    "drag",
    "scroll",
    "type_text",
    "hotkey",
    "wait",
  ]);
  for (const field of [
    "refId",
    "value",
    "x",
    "y",
    "button",
    "clicks",
    "fromX",
    "fromY",
    "toX",
    "toY",
    "deltaX",
    "deltaY",
    "text",
    "spec",
    "durationMs",
  ]) {
    assert.ok(field in actionItem.properties, `flat DesktopActionSchema missing field ${field}`);
  }
});

test("forwards DesktopTool RPC and preserves BOTH text and image content blocks plus AbortSignal", async () => {
  const calls = [];
  globalThis.desktopConnects = [];
  globalThis.desktopEngine = async (method, params, options) => {
    calls.push({ method, params, options });
    return {
      text: "Captured Safari (1280x800, scale=2.0)",
      images: [{ data: SAMPLE_PNG_B64, mimeType: "image/png" }],
      isError: false,
    };
  };

  const tools = registerWithEnv({});
  const ac = new AbortController();
  const shotArgs = { windowId: 200, region: { x: 10, y: 20, width: 300, height: 200 }, format: "png" };
  const result = await tools.get("desktop_screenshot").execute("call-shot-1", shotArgs, ac.signal);

  assert.equal(result.isError, undefined);
  assert.deepEqual(result.content, [
    { type: "text", text: "Captured Safari (1280x800, scale=2.0)" },
    { type: "image", data: SAMPLE_PNG_B64, mimeType: "image/png" },
  ]);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "DesktopTool");
  assert.deepEqual(calls[0].params, {
    chatId: "chat-desktop",
    tool: "desktop_screenshot",
    args: shotArgs,
    toolCallId: "call-shot-1",
  });
  assert.equal(calls[0].options.signal, ac.signal);

  // Direct shared descriptor handler (Claude / Antigravity path) produces identical text + image blocks.
  const descriptor = DESKTOP_TOOL_DESCRIPTORS.find((t) => t.name === "desktop_screenshot");
  const viaDescriptor = await descriptor.handler(shotArgs, { toolUseId: "toolu_shot_2", signal: ac.signal });
  assert.equal(viaDescriptor.isError, undefined);
  assert.deepEqual(viaDescriptor.content, result.content);
  assert.equal(calls[1].params.toolCallId, "toolu_shot_2");
});

test("preserves isError on engine refusals and wraps IPC errors with tool label + redials on IPC drop", async () => {
  const tools = registerWithEnv({});
  globalThis.desktopEngine = async () => ({
    text: "Desktop control is blocked for sensitive app 1Password.",
    images: [],
    isError: true,
  });
  const refused = await tools.get("desktop_act").execute("call-refuse", {
    actions: [{ type: "hotkey", spec: "cmd+v" }],
  });
  assert.equal(refused.isError, true);
  assert.deepEqual(refused.content, [
    { type: "text", text: "Desktop control is blocked for sensitive app 1Password." },
  ]);

  // Refusal that also includes diagnostic image preserves both blocks + isError.
  globalThis.desktopEngine = async () => ({
    text: "Action failed after partial capture",
    images: [{ data: SAMPLE_PNG_B64, mimeType: "image/png" }],
    isError: true,
  });
  const refusedWithImage = await tools.get("desktop_screenshot").execute("call-err-img", {});
  assert.equal(refusedWithImage.isError, true);
  assert.equal(refusedWithImage.content.length, 2);
  assert.equal(refusedWithImage.content[1].type, "image");
  assert.equal(refusedWithImage.content[1].data, SAMPLE_PNG_B64);

  // Thrown IPC error returns isError naming the tool label and resets the connection for redial.
  const connectsBefore = globalThis.desktopConnects.length;
  globalThis.desktopEngine = async () => {
    throw new Error("Engine IPC closed");
  };
  const failed = await tools.get("desktop_windows").execute("call-ipc-drop", {});
  assert.equal(failed.isError, true);
  assert.deepEqual(failed.content, [{ type: "text", text: "Desktop windows failed: Engine IPC closed" }]);

  globalThis.desktopEngine = async () => ({ text: "[]" });
  const recovered = await tools.get("desktop_windows").execute("call-redial", {});
  assert.equal(recovered.isError, undefined);
  assert.equal(globalThis.desktopConnects.length, connectsBefore + 1, "IPC drop triggers redial");
});

test("Pi extension env gating requires both CYPHER_DESKTOP_CONTROL and CYPHER_CHAT_ID", () => {
  assert.equal(registerWithEnv({ CYPHER_DESKTOP_CONTROL: undefined }).size, 0);
  assert.equal(registerWithEnv({ CYPHER_DESKTOP_CONTROL: "" }).size, 0);
  assert.equal(registerWithEnv({ CYPHER_CHAT_ID: undefined }).size, 0);
  assert.equal(registerWithEnv({ CYPHER_DESKTOP_CONTROL: "1", CYPHER_CHAT_ID: "chat-ok" }).size, 4);
});

test("multiplexed worker AsyncLocalStorage gating isolates desktopControlEnabled, lockedTools, chatId, and onClose", async () => {
  const sym = Symbol.for("cypher.pi.sessionContext.v1");
  const prevStorage = globalThis[sym];
  const storage = new AsyncLocalStorage();
  globalThis[sym] = storage;
  globalThis.desktopCloses = [];

  try {
    // 1. desktopControlEnabled=false registers nothing even when ambient env has CYPHER_DESKTOP_CONTROL=1.
    const disabledTools = new Map();
    storage.run(
      { chatId: "chat-off", desktopControlEnabled: false, engineClientModule: client },
      () => extension({ registerTool: (t) => disabledTools.set(t.name, t) }),
    );
    assert.equal(disabledTools.size, 0);

    // 2. lockedTools without desktop tools registers nothing even if desktopControlEnabled=true.
    const lockedOut = new Map();
    storage.run(
      { chatId: "chat-locked", desktopControlEnabled: true, lockedTools: ["read", "bash"], engineClientModule: client },
      () => extension({ registerTool: (t) => lockedOut.set(t.name, t) }),
    );
    assert.equal(lockedOut.size, 0);

    // 3. Enabled session registers all 4, forwards its own chatId, and closes engine client on onClose.
    const closeHooks = [];
    const enabledTools = new Map();
    const ctx = {
      chatId: "chat-worker-A",
      desktopControlEnabled: true,
      engineClientModule: client,
      engineSocket: "/tmp/worker-a.sock",
      onClose: (fn) => closeHooks.push(fn),
    };
    storage.run(ctx, () => extension({ registerTool: (t) => enabledTools.set(t.name, t) }));
    assert.equal(enabledTools.size, 4);

    let seenParams;
    globalThis.desktopEngine = async (_method, params) => {
      seenParams = params;
      return { text: "ok" };
    };
    await storage.run(ctx, () => enabledTools.get("desktop_windows").execute("w-1", { action: "list" }));
    assert.equal(seenParams.chatId, "chat-worker-A");

    assert.equal(closeHooks.length, 1);
    await closeHooks[0]();
    assert.equal(globalThis.desktopCloses.length, 1);
    assert.equal(globalThis.desktopCloses[0].socketPath, "/tmp/worker-a.sock");
  } finally {
    if (prevStorage === undefined) delete globalThis[sym];
    else globalThis[sym] = prevStorage;
  }
});

test("forwards desktop_windows open_app and desktop_act maxSettleMs cleanly", async () => {
  const calls = [];
  globalThis.desktopEngine = async (method, params) => {
    calls.push({ method, params });
    return {
      text: JSON.stringify({
        appName: "Notes",
        bundleId: "com.apple.Notes",
        launched: true,
        activated: true,
      }),
      images: [],
      isError: false,
    };
  };

  const tools = registerWithEnv({});
  const openArgs = { action: "open_app", appName: "Notes", bundleId: "com.apple.Notes" };
  const openRes = await tools.get("desktop_windows").execute("call-open-1", openArgs);
  assert.equal(openRes.isError, undefined);
  assert.deepEqual(calls[0].params, {
    chatId: "chat-desktop",
    tool: "desktop_windows",
    args: openArgs,
    toolCallId: "call-open-1",
  });

  const actArgs = {
    actions: [{ type: "click", x: 100, y: 200 }],
    maxSettleMs: 1500,
  };
  await tools.get("desktop_act").execute("call-act-settle", actArgs);
  assert.deepEqual(calls[1].params, {
    chatId: "chat-desktop",
    tool: "desktop_act",
    args: actArgs,
    toolCallId: "call-act-settle",
  });
});
