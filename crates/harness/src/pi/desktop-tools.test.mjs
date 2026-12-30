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
  DESKTOP_RUN_PROMPT,
  DESKTOP_TOOL_DESCRIPTORS,
  DESKTOP_RUN_TOOL_DESCRIPTORS,
  PRUNED_SCREENSHOT_PLACEHOLDER,
  DEFAULT_DESKTOP_IMAGE_WINDOW,
  parseDesktopImageWindow,
  pruneOldDesktopScreenshots,
} = await import("./desktop-tools.ts");

const SAMPLE_PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

function registerWithEnv(envPatch, eventsOut) {
  const prev = {};
  for (const [k, v] of Object.entries(envPatch)) {
    prev[k] = process.env[k];
    if (v === undefined) delete process.env[k];
    else process.env[k] = v;
  }
  const registered = new Map();
  try {
    extension({
      registerTool: (tool) => registered.set(tool.name, tool),
      on: (event, handler) => {
        if (eventsOut) eventsOut.set(event, handler);
      },
    });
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

  // Prompt guidance reflects v3 3-tier execution, short batches, AX-ref-only expectedGeneration,
  // multi-window open_app, auto pause/resume, region zoom, and Esc abort — without isolated Chrome noise.
  assert.match(DESKTOP_CONTROL_PROMPT, /desktop_windows.*desktop_inspect_ui/);
  assert.match(DESKTOP_CONTROL_PROMPT, /open_app/);
  assert.match(DESKTOP_CONTROL_PROMPT, /visibleWindowIds/);
  assert.match(DESKTOP_CONTROL_PROMPT, /focusMode/);
  assert.match(DESKTOP_CONTROL_PROMPT, /3-tier execution/);
  assert.match(DESKTOP_CONTROL_PROMPT, /not_sent_reobserve/);
  assert.match(DESKTOP_CONTROL_PROMPT, /resumed_reobserve/);
  assert.match(DESKTOP_CONTROL_PROMPT, /observe/);
  assert.match(DESKTOP_CONTROL_PROMPT, /ax_menu/);
  assert.match(DESKTOP_CONTROL_PROMPT, /screenshotAfter/);
  assert.match(DESKTOP_CONTROL_PROMPT, /inspectAfter/);
  assert.match(DESKTOP_CONTROL_PROMPT, /read_file/);
  assert.match(DESKTOP_CONTROL_PROMPT, /pixels/);
  assert.match(DESKTOP_CONTROL_PROMPT, /-250/);
  assert.match(DESKTOP_CONTROL_PROMPT, /@\(x,y\)/);
  assert.match(DESKTOP_CONTROL_PROMPT, /\[disabled\]/);
  assert.match(DESKTOP_CONTROL_PROMPT, /maxSettleMs/);
  assert.match(DESKTOP_CONTROL_PROMPT, /expectedGeneration.*NOT needed for coordinate/);
  assert.match(DESKTOP_CONTROL_PROMPT, /coordinateSpace.*"image"/);
  assert.match(DESKTOP_CONTROL_PROMPT, /region/);
  assert.match(DESKTOP_CONTROL_PROMPT, /desktop_act/);
  assert.match(DESKTOP_CONTROL_PROMPT, /Esc/);
  assert.doesNotMatch(DESKTOP_CONTROL_PROMPT, /isolated Chrome|open_browser/);
  assert.doesNotMatch(DESKTOP_RUN_PROMPT, /isolated Chrome|browserUrl/);

  // Verify schema keys match crates/engine/src/computer_use/tools.rs verbatim.
  const byName = Object.fromEntries(DESKTOP_TOOL_DESCRIPTORS.map((t) => [t.name, t.parameters]));
  assert.deepEqual(Object.keys(byName.desktop_windows.properties).sort(), [
    "action",
    "activate",
    "appName",
    "bundleId",
    "focusMode",
    "observe",
    "url",
    "waitMs",
    "windowId",
  ]);
  assert.deepEqual(
    byName.desktop_windows.properties.action.anyOf.map((v) => v.const),
    ["list", "focus", "open_app", "open_browser", "observe_browser", "close_browser"],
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
    "focusMode",
    "inspectAfter",
    "maxSettleMs",
    "screenshotAfter",
    "settleMs",
    "target",
  ]);
  assert.equal(byName.desktop_act.properties.settleMs.maximum, 5000);
  assert.match(byName.desktop_act.properties.expectedGeneration.description, /Required ONLY for AX ref actions/);
  assert.match(byName.desktop_act.properties.inspectAfter.description, /AX outline/);
  assert.equal(byName.desktop_act.properties.maxSettleMs.maximum, 5000);

  // Flat DesktopActionSchema keeps a single object schema with all 10 action types and passthrough aliases.
  const actionItem = byName.desktop_act.properties.actions.items;
  assert.equal(actionItem.type, "object");
  assert.equal(actionItem.additionalProperties, true);
  assert.deepEqual(actionItem.required, ["type"]);
  const actionTypes = actionItem.properties.type.anyOf.map((variant) => variant.const);
  assert.deepEqual(actionTypes, [
    "ax_press",
    "ax_set_value",
    "ax_menu",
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
    "path",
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
    "paste",
    "spec",
    "durationMs",
  ]) {
    assert.ok(field in actionItem.properties, `flat DesktopActionSchema missing field ${field}`);
  }
  assert.match(actionItem.properties.deltaX.description, /pixels/);
  assert.match(actionItem.properties.deltaY.description, /pixels/);
  assert.match(actionItem.properties.deltaY.description, /-250/);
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
    throw new Error("Engine IPC closed /private/path");
  };
  const failed = await tools.get("desktop_windows").execute("call-ipc-drop", {});
  assert.equal(failed.isError, true);
  assert.deepEqual(failed.content, [{ type: "text", text: "Desktop windows failed: desktop RPC unavailable or interrupted" }]);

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
      desktopGrant: "test-grant-A",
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
    assert.equal(seenParams.desktopGrant, "test-grant-A");
    assert.ok(!JSON.stringify(seenParams.args).includes("test-grant-A"));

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

test("isolated Chrome uses the same Pi RPC; keeps generation, one action, image and refusal without replay", async () => {
  const calls = [];
  globalThis.desktopEngine = async (_, params) => {
    calls.push(params);
    if (calls.length > 1) return { text: "Stale page", images: [], isError: true };
    return { text: '{"generation":73}', images: [{ data: SAMPLE_PNG_B64, mimeType: "image/png" }] };
  };
  const tools = registerWithEnv({});
  const open = { action: "open_browser", url: "https://fixture.cu22.test/" };
  const page = await tools.get("desktop_windows").execute("page", open);
  assert.equal(page.content[1].data, SAMPLE_PNG_B64);
  const input = {
    target: "isolated_browser", expectedGeneration: 73,
    action: { type: "drag", fromX: 50, fromY: 150, toX: 251, toY: 150 },
  };
  const refused = await tools.get("desktop_act").execute("draw", input);
  assert.equal(refused.isError, true);
  assert.deepEqual(calls.map(c => [c.tool, c.args]), [["desktop_windows", open], ["desktop_act", input]]);
});

test("AX generation and uncertain-result guidance reach the model without replay", async () => {
  const calls = [];
  const dispatch = JSON.stringify({
    deliveryRoute: "background_ax", status: "dispatched_unverified", effectVerified: false,
  });
  const refused = "[effect.unobserved] Inspect the bound window. Do not replay.";
  globalThis.desktopEngine = async (_, params) => {
    calls.push(params);
    return { text: calls.length === 1 ? dispatch : refused, images: [], isError: calls.length > 1 };
  };
  const tool = registerWithEnv({}).get("desktop_act");
  const args = { action: { type: "ax_press", refId: "e5" }, expectedGeneration: 173, screenshotAfter: false };
  const sent = await tool.execute("press-once", args);
  assert.deepEqual(calls.map(c => c.args), [args]);
  assert.equal(sent.content[0].text, dispatch);
  const denied = await tool.execute("no-dependent-step", { action: { type: "hotkey", key: "return" } });
  assert.equal(denied.isError, true);
  assert.equal(denied.content[0].text, refused);
  assert.equal(calls.length, 2);
});

test("local handoff returns a fresh observation, not an automatic replay or model approval", async () => {
  const calls = [];
  const result = JSON.stringify({ status: "resumed_reobserve", dispatch: "not_sent",
    completed: false, generation: 71, screenshot: { imageGeneration: 2 ** 50 + 101 } });
  globalThis.desktopEngine = async (_, params) => {
    calls.push(params);
    return { text: result, images: [], isError: false };
  };
  const tools = registerWithEnv({});
  const args = { action: { type: "ax_press", refId: "e1" }, expectedGeneration: 22 };
  const reply = await tools.get("desktop_act").execute("one", args);
  assert.equal(reply.content[0].text, result);
  assert.deepEqual(calls.map(c => c.args), [args]);
  assert.equal(tools.has("desktop_continue"), false);
  assert.match(DESKTOP_TOOL_DESCRIPTORS.find(d => d.name === "desktop_act")
    .parameters.properties.expectedGeneration.description, /ax_press and ax_set_value/);
});

test("Mode B (CYPHER_DESKTOP_CONTROL=run) exposes ONLY desktop_run and forwards DesktopTool RPC", async () => {
  assert.deepEqual(
    DESKTOP_RUN_TOOL_DESCRIPTORS.map((t) => t.name),
    ["desktop_run"],
  );
  const runDesc = DESKTOP_RUN_TOOL_DESCRIPTORS[0];
  assert.equal(runDesc.exposure, "model-only");
  assert.deepEqual(Object.keys(runDesc.parameters.properties).sort(), ["app", "backgroundOnly", "browserUrl", "goal", "maxSteps"]);
  assert.deepEqual(runDesc.parameters.required, ["goal"]);
  assert.equal(runDesc.parameters.properties.maxSteps.minimum, 1);
  assert.equal(runDesc.parameters.properties.maxSteps.maximum, 40);
  assert.match(runDesc.parameters.properties.maxSteps.description, /default 25, max 40/);
  assert.match(DESKTOP_RUN_PROMPT, /desktop_run/);
  assert.match(DESKTOP_RUN_PROMPT, /Esc/);

  // Standalone env mode="run" registers ONLY desktop_run (not the 4 direct tools).
  const registered = registerWithEnv({ CYPHER_DESKTOP_CONTROL: "run", CYPHER_CHAT_ID: "chat-run" });
  assert.deepEqual([...registered.keys()], ["desktop_run"]);

  const calls = [];
  globalThis.desktopEngine = async (method, params) => {
    calls.push({ method, params });
    return {
      text: JSON.stringify({ summary: "Opened Notes", steps: 2, finalScreenshotPath: "/tmp/final.jpg" }),
      images: [{ data: SAMPLE_PNG_B64, mimeType: "image/jpeg" }],
      isError: false,
    };
  };
  const args = { goal: "Create a note titled Hello", app: "Notes", maxSteps: 10, backgroundOnly: true };
  const result = await registered.get("desktop_run").execute("call-run-1", args);
  assert.equal(result.isError, undefined);
  assert.equal(result.content.length, 2);
  assert.equal(result.content[1].type, "image");
  assert.deepEqual(calls[0], {
    method: "DesktopTool",
    params: { chatId: "chat-desktop", tool: "desktop_run", args, toolCallId: "call-run-1" },
  });

  // Multiplexed worker sessionCtx with desktopControlMode="run" exposes ONLY desktop_run and uses its own chatId.
  const sym = Symbol.for("cypher.pi.sessionContext.v1");
  const prevStorage = globalThis[sym];
  const storage = new AsyncLocalStorage();
  globalThis[sym] = storage;
  try {
    const workerRunTools = new Map();
    const ctx = {
      chatId: "chat-worker-run",
      desktopControlEnabled: true,
      desktopControlMode: "run",
      engineClientModule: client,
    };
    storage.run(ctx, () => extension({ registerTool: (t) => workerRunTools.set(t.name, t) }));
    assert.deepEqual([...workerRunTools.keys()], ["desktop_run"]);
    await storage.run(ctx, () => workerRunTools.get("desktop_run").execute("call-worker-run", { goal: "Check Mail" }));
    assert.equal(calls[1].params.chatId, "chat-worker-run");
    assert.equal(calls[1].params.tool, "desktop_run");
  } finally {
    if (prevStorage === undefined) delete globalThis[sym];
    else globalThis[sym] = prevStorage;
  }
});

test("pruneOldDesktopScreenshots keeps latest N screenshots and preserves system, tool_use, and thinking blocks", () => {
  assert.equal(DEFAULT_DESKTOP_IMAGE_WINDOW, 2);
  assert.equal(parseDesktopImageWindow("2"), 2);
  assert.equal(parseDesktopImageWindow("0"), 0);
  assert.equal(parseDesktopImageWindow("-1"), undefined);
  assert.equal(parseDesktopImageWindow(""), undefined);

  const systemMsg = { role: "system", content: "Static cached prefix" };
  const assistant1 = {
    role: "assistant",
    content: [
      { type: "thinking", thinking: "Step 1 reasoning", thinkingSignature: "sig-1" },
      { type: "redacted_thinking", data: "opaque-redacted-blob" },
      { type: "text", text: "Taking screenshot 1" },
      { type: "toolCall", id: "call-1", name: "desktop_screenshot", arguments: {} },
    ],
  };
  const result1 = {
    role: "toolResult",
    toolCallId: "call-1",
    toolName: "desktop_screenshot",
    content: [
      { type: "text", text: "Shot 1 meta" },
      { type: "image", data: "img-1", mimeType: "image/jpeg" },
    ],
  };
  const assistant2 = {
    role: "assistant",
    content: [
      { type: "thinking", thinking: "Step 2 reasoning", thoughtSignature: "sig-2" },
      { type: "tool_use", id: "call-2", name: "desktop_act", input: { action: { type: "click", x: 10, y: 20 } } },
    ],
  };
  const result2 = {
    role: "user",
    content: [
      {
        type: "tool_result",
        tool_use_id: "call-2",
        content: [
          { type: "text", text: "Shot 2 meta" },
          { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "img-2" } },
        ],
      },
    ],
  };
  const result3 = {
    role: "toolResult",
    toolCallId: "call-3",
    toolName: "desktop_act",
    content: [
      { type: "text", text: "Shot 3 meta" },
      { type: "image", data: "img-3", mimeType: "image/jpeg" },
    ],
  };
  const result4 = {
    role: "toolResult",
    toolCallId: "call-4",
    toolName: "desktop_act",
    content: [
      { type: "text", text: "Shot 4 meta" },
      { type: "image", data: "img-4", mimeType: "image/png" },
    ],
  };

  const original = [systemMsg, assistant1, result1, assistant2, result2, result3, result4];
  const snapshotBefore = JSON.stringify(original);

  const pruned = pruneOldDesktopScreenshots(original, 2);

  // Input is never mutated.
  assert.equal(JSON.stringify(original), snapshotBefore);
  // System prompt and assistant thinking/redacted_thinking/tool_use messages keep reference equality.
  assert.equal(pruned[0], systemMsg);
  assert.equal(pruned[1], assistant1);
  assert.equal(pruned[3], assistant2);
  // Latest 2 screenshot messages (result3, result4) stay untouched with image blocks intact.
  assert.equal(pruned[5], result3);
  assert.equal(pruned[6], result4);
  // Older screenshot blocks (result1, result2) are replaced with exact placeholder text.
  assert.deepEqual(pruned[2].content, [
    { type: "text", text: "Shot 1 meta" },
    { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
  ]);
  assert.deepEqual(pruned[4].content, [
    {
      type: "tool_result",
      tool_use_id: "call-2",
      content: [
        { type: "text", text: "Shot 2 meta" },
        { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
      ],
    },
  ]);

  // When image count <= keepLatest, returns original array reference directly.
  assert.equal(pruneOldDesktopScreenshots(original, 4), original);
});

test("Pi extension registers context pruning hook ONLY when CYPHER_DESKTOP_IMAGE_WINDOW is set", () => {
  const withoutWindowEvents = new Map();
  registerWithEnv({ CYPHER_DESKTOP_CONTROL: "1", CYPHER_CHAT_ID: "chat-direct", CYPHER_DESKTOP_IMAGE_WINDOW: undefined }, withoutWindowEvents);
  assert.equal(withoutWindowEvents.has("context"), false, "direct mode without image window registers no context hook");

  const withWindowEvents = new Map();
  registerWithEnv({ CYPHER_DESKTOP_CONTROL: "1", CYPHER_CHAT_ID: "chat-sub", CYPHER_DESKTOP_IMAGE_WINDOW: "2" }, withWindowEvents);
  assert.equal(withWindowEvents.has("context"), true, "sub-runner mode registers Pi context hook");

  const hook = withWindowEvents.get("context");
  const msgs = [
    { role: "toolResult", content: [{ type: "image", data: "a", mimeType: "image/jpeg" }] },
    { role: "toolResult", content: [{ type: "image", data: "b", mimeType: "image/jpeg" }] },
    { role: "toolResult", content: [{ type: "image", data: "c", mimeType: "image/jpeg" }] },
  ];
  const out = hook({ messages: msgs });
  assert.ok(out && Array.isArray(out.messages));
  assert.deepEqual(out.messages[0].content, [{ type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER }]);
  assert.equal(out.messages[1].content[0].type, "image");
  assert.equal(out.messages[2].content[0].type, "image");
});
