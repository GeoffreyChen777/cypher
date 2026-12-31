import assert from "node:assert/strict";
import { test } from "node:test";

import {
  DEFAULT_DESKTOP_IMAGE_WINDOW,
  PRUNED_SCREENSHOT_PLACEHOLDER,
  isDesktopImageBlock,
  parseDesktopImageWindow,
  pruneOldDesktopScreenshots,
  pruneToolResultImages,
} from "./desktop-image-pruning.ts";

test("parseDesktopImageWindow parses non-negative integers and rejects invalid values", () => {
  assert.equal(DEFAULT_DESKTOP_IMAGE_WINDOW, 2);
  assert.equal(parseDesktopImageWindow(2), 2);
  assert.equal(parseDesktopImageWindow("3"), 3);
  assert.equal(parseDesktopImageWindow("0"), 0);
  assert.equal(parseDesktopImageWindow(2.9), 2);
  assert.equal(parseDesktopImageWindow(-1), undefined);
  assert.equal(parseDesktopImageWindow("abc"), undefined);
  assert.equal(parseDesktopImageWindow(""), undefined);
  assert.equal(parseDesktopImageWindow(null), undefined);
  assert.equal(parseDesktopImageWindow(undefined), undefined);
});

test("isDesktopImageBlock recognizes Pi, Anthropic, OpenAI, and Gemini/Agy image blocks", () => {
  assert.equal(isDesktopImageBlock({ type: "image", data: "abc", mimeType: "image/jpeg" }), true);
  assert.equal(isDesktopImageBlock({ type: "image_url", image_url: { url: "data:image/png;base64,abc" } }), true);
  assert.equal(isDesktopImageBlock({ type: "input_image", image_url: "data:image/jpeg;base64,abc" }), true);
  assert.equal(isDesktopImageBlock({ inlineData: { mimeType: "image/png", data: "abc" } }), true);
  assert.equal(isDesktopImageBlock({ type: "text", text: "hello" }), false);
  assert.equal(isDesktopImageBlock({ type: "thinking", thinking: "secret" }), false);
  assert.equal(isDesktopImageBlock({ type: "redacted_thinking", data: "opaque" }), false);
  assert.equal(isDesktopImageBlock({ inlineData: { mimeType: "application/pdf", data: "abc" } }), false);
});

test("pruneOldDesktopScreenshots retains latest N screenshots across formats and preserves static prefix & thinking blocks", () => {
  const systemMsg = {
    role: "system",
    content: [{ type: "text", text: "Static system prefix + tool definitions", cache_control: { type: "ephemeral" } }],
  };
  const assistantTurn1 = {
    role: "assistant",
    content: [
      { type: "thinking", thinking: "Inspecting window layout", thinkingSignature: "sig-turn-1" },
      { type: "redacted_thinking", data: "opaque-redacted-1" },
      { type: "text", text: "Capturing initial view." },
      { type: "tool_use", id: "toolu_1", name: "desktop_screenshot", input: { windowId: 10 } },
    ],
  };
  const piToolResult1 = {
    role: "toolResult",
    toolCallId: "toolu_1",
    toolName: "desktop_screenshot",
    content: [
      { type: "text", text: "Shot 1 (Notes)" },
      { type: "image", data: "b64-1", mimeType: "image/jpeg" },
    ],
  };
  const assistantTurn2 = {
    role: "assistant",
    content: [
      { type: "thinking", thinking: "Clicking compose", thoughtSignature: "agy-sig-2" },
      { type: "toolCall", id: "toolu_2", name: "desktop_act", arguments: { action: { type: "click", x: 10, y: 20 } } },
    ],
  };
  const anthropicToolResult2 = {
    role: "user",
    content: [
      {
        type: "tool_result",
        tool_use_id: "toolu_2",
        content: [
          { type: "text", text: "Shot 2 (after click)" },
          { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "b64-2" } },
        ],
      },
    ],
  };
  const openaiToolResult3 = {
    role: "tool",
    tool_call_id: "toolu_3",
    content: [
      { type: "text", text: "Shot 3 (after type)" },
      { type: "image_url", image_url: { url: "data:image/jpeg;base64,b64-3" } },
    ],
  };
  const agyInlineResult4 = {
    role: "user",
    content: [
      { type: "text", text: "Shot 4 (final)" },
      { inlineData: { mimeType: "image/png", data: "b64-4" } },
    ],
  };

  const messages = [
    systemMsg,
    assistantTurn1,
    piToolResult1,
    assistantTurn2,
    anthropicToolResult2,
    openaiToolResult3,
    agyInlineResult4,
  ];
  const serializedBefore = JSON.stringify(messages);

  const keep2 = pruneOldDesktopScreenshots(messages, 2);
  // Input array and nested objects are never mutated.
  assert.equal(JSON.stringify(messages), serializedBefore);

  // Static prefix, assistant messages (with thinking + redacted_thinking + signatures + tool_use),
  // and latest 2 screenshots keep exact object references!
  assert.equal(keep2[0], systemMsg);
  assert.equal(keep2[1], assistantTurn1);
  assert.equal(keep2[3], assistantTurn2);
  assert.equal(keep2[5], openaiToolResult3);
  assert.equal(keep2[6], agyInlineResult4);

  // Older screenshots (1 and 2) are replaced with the exact compact placeholder text.
  assert.deepEqual(keep2[2].content, [
    { type: "text", text: "Shot 1 (Notes)" },
    { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
  ]);
  assert.deepEqual(keep2[4].content, [
    {
      type: "tool_result",
      tool_use_id: "toolu_2",
      content: [
        { type: "text", text: "Shot 2 (after click)" },
        { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
      ],
    },
  ]);

  // Window of 3 keeps shots 2, 3, 4 and prunes only shot 1.
  const keep3 = pruneOldDesktopScreenshots(messages, 3);
  assert.deepEqual(keep3[2].content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.equal(keep3[4], anthropicToolResult2);
  assert.equal(keep3[5], openaiToolResult3);
  assert.equal(keep3[6], agyInlineResult4);

  // Wrapped driver HostEntry records (`{ type: "message", message: { role, content } }`) also prune cleanly.
  const entries = [
    { type: "message", message: piToolResult1 },
    { type: "message", message: openaiToolResult3 },
    { type: "message", message: agyInlineResult4 },
  ];
  const prunedEntries = pruneOldDesktopScreenshots(entries, 1);
  assert.deepEqual(prunedEntries[0].message.content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.deepEqual(prunedEntries[1].message.content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.equal(prunedEntries[2], entries[2]);
});

test("pruneToolResultImages enforces per-result image cap cleanly", () => {
  const result = {
    content: [
      { type: "text", text: "Two captures" },
      { type: "image", data: "old", mimeType: "image/jpeg" },
      { type: "image", data: "new", mimeType: "image/png" },
    ],
  };
  const keep1 = pruneToolResultImages(result, 1);
  assert.deepEqual(keep1.content, [
    { type: "text", text: "Two captures" },
    { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
    { type: "image", data: "new", mimeType: "image/png" },
  ]);
  const keep0 = pruneToolResultImages(result, 0);
  assert.deepEqual(keep0.content, [
    { type: "text", text: "Two captures" },
    { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
    { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER },
  ]);
  assert.equal(pruneToolResultImages(result, 2), result);
});
