/**
 * Sliding-window screenshot pruning for dedicated `desktop_run` sub-loops.
 *
 * Keeps full inline image blocks for only the latest `keepLatest` screenshots in
 * conversation history (default 2, configurable via `CYPHER_DESKTOP_IMAGE_WINDOW`
 * or start config `desktopImageWindow`) and replaces older screenshot image blocks
 * with `{ type: "text", text: "[earlier screenshot pruned; see action log]" }`.
 *
 * Guarantees:
 * - Pure / immutable: never mutates input arrays or message objects.
 * - Preserves static system prompts, tool definitions, assistant messages, text and
 *   tool_use / toolCall blocks untouched (preserving prompt-cache static prefix).
 * - NEVER strips, mutates, or reorders preserved-thinking blocks (`thinking`,
 *   `redacted_thinking`, `thinkingSignature`, `thoughtSignature`, `reasoning`, etc.).
 */
import type { ToolResult } from "./tool.ts";

export const PRUNED_SCREENSHOT_PLACEHOLDER = "[earlier screenshot pruned; see action log]";
export const DEFAULT_DESKTOP_IMAGE_WINDOW = 2;

export function parseDesktopImageWindow(raw: unknown): number | undefined {
  if (typeof raw === "number") {
    if (!Number.isFinite(raw) || raw < 0) return undefined;
    return Math.floor(raw);
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return undefined;
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed) || parsed < 0) return undefined;
    return Math.floor(parsed);
  }
  return undefined;
}

export function isDesktopImageBlock(block: unknown): boolean {
  if (!block || typeof block !== "object") return false;
  const record = block as Record<string, unknown>;
  const type = record.type;
  if (type === "image" || type === "image_url" || type === "input_image") return true;
  if (record.inlineData && typeof record.inlineData === "object") {
    const mime = (record.inlineData as Record<string, unknown>).mimeType;
    if (typeof mime === "string" && mime.toLowerCase().startsWith("image/")) return true;
  }
  return false;
}

function isPrunableRole(role: unknown): boolean {
  return role === "toolResult" || role === "tool" || role === "user";
}

function unwrapMessageObject(entry: unknown): Record<string, unknown> | undefined {
  if (!entry || typeof entry !== "object") return undefined;
  const record = entry as Record<string, unknown>;
  if (typeof record.role === "string") return record;
  if (record.type === "message" && record.message && typeof record.message === "object") {
    const inner = record.message as Record<string, unknown>;
    if (typeof inner.role === "string") return inner;
  }
  return undefined;
}

function countImagesInContent(content: unknown): number {
  if (!Array.isArray(content)) return 0;
  let count = 0;
  for (const block of content) {
    if (isDesktopImageBlock(block)) {
      count += 1;
    } else if (block && typeof block === "object" && (block as Record<string, unknown>).type === "tool_result") {
      count += countImagesInContent((block as Record<string, unknown>).content);
    }
  }
  return count;
}

function pruneContentBlocksReverse(
  content: readonly unknown[],
  state: { remaining: number },
): { content: unknown[]; changed: boolean } {
  const out = content.slice();
  let changed = false;
  for (let i = out.length - 1; i >= 0; i--) {
    const block = out[i];
    if (isDesktopImageBlock(block)) {
      if (state.remaining > 0) {
        state.remaining -= 1;
      } else {
        out[i] = { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER };
        changed = true;
      }
      continue;
    }
    if (block && typeof block === "object") {
      const record = block as Record<string, unknown>;
      if (record.type === "tool_result" && Array.isArray(record.content)) {
        const nested = pruneContentBlocksReverse(record.content, state);
        if (nested.changed) {
          out[i] = { ...record, content: nested.content };
          changed = true;
        }
      }
    }
  }
  return changed ? { content: out, changed: true } : { content: content as unknown[], changed: false };
}

/**
 * Scan user/tool-result messages in reverse chronological order, keep the latest
 * `keepLatest` screenshot image blocks intact, and replace older image blocks with
 * `{ type: "text", text: "[earlier screenshot pruned; see action log]" }`.
 */
export function pruneOldDesktopScreenshots<T>(
  messages: readonly T[],
  keepLatest: number = DEFAULT_DESKTOP_IMAGE_WINDOW,
): T[] {
  if (!Array.isArray(messages) || messages.length === 0) return messages as T[];
  const normalizedKeep =
    typeof keepLatest === "number" && Number.isFinite(keepLatest) && keepLatest >= 0
      ? Math.floor(keepLatest)
      : DEFAULT_DESKTOP_IMAGE_WINDOW;

  let totalImages = 0;
  for (const entry of messages) {
    const msg = unwrapMessageObject(entry);
    if (!msg || !isPrunableRole(msg.role)) continue;
    totalImages += countImagesInContent(msg.content);
  }
  if (totalImages <= normalizedKeep) return messages as T[];

  const state = { remaining: normalizedKeep };
  const out = messages.slice();
  let changed = false;
  for (let i = out.length - 1; i >= 0; i--) {
    const entry = out[i];
    const msg = unwrapMessageObject(entry);
    if (!msg || !isPrunableRole(msg.role) || !Array.isArray(msg.content)) continue;
    const pruned = pruneContentBlocksReverse(msg.content, state);
    if (!pruned.changed) continue;
    changed = true;
    if (entry === msg) {
      out[i] = { ...msg, content: pruned.content } as T;
    } else {
      out[i] = { ...(entry as Record<string, unknown>), message: { ...msg, content: pruned.content } } as T;
    }
  }
  return changed ? out : (messages as T[]);
}

/**
 * Enforce `keepLatest` within one tool result (e.g. when `keepLatest === 0` or a
 * tool result contains more than `keepLatest` image blocks).
 */
export function pruneToolResultImages(result: ToolResult, keepLatest: number): ToolResult {
  if (!Array.isArray(result.content) || result.content.length === 0) return result;
  const normalizedKeep =
    typeof keepLatest === "number" && Number.isFinite(keepLatest) && keepLatest >= 0
      ? Math.floor(keepLatest)
      : DEFAULT_DESKTOP_IMAGE_WINDOW;
  if (countImagesInContent(result.content) <= normalizedKeep) return result;
  const pruned = pruneContentBlocksReverse(result.content, { remaining: normalizedKeep });
  if (!pruned.changed) return result;
  return { ...result, content: pruned.content as ToolResult["content"] };
}
