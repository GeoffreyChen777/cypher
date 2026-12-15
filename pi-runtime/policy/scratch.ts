/**
 * Cypher-minted internal folders whose directory names are opaque ids rather than user-chosen
 * project names:
 *
 * - Quick chats' scratch folders: `<temp>/cypher-scratch/<chat id>` (`crates/proto/src/scratch.rs`,
 *   pinned by `protocol/vectors/scratch-folder-v1.json`).
 * - Workspace bot folders: `<data>/orgs/<org>/<user>/bots/<bot id>` and
 *   `<data>/profiles/<name>/bots/<bot id>` (`crates/engine/src/bots.rs`, `config.ts` `ownFolders`).
 * - Memory consolidation / reclaim pass folders: `<data>/orgs/<org>/<user>/memory/<store id>` and
 *   `<data>/profiles/<name>/memory/<store id>` (`crates/engine/src/memory/passes.rs`).
 *
 * Pure path-shape helpers (no filesystem access), so `card.ts` stays pure and clients/policy agree.
 */

/** The directory under the host's temp dir that holds every scratch folder (proto `SCRATCH_ROOT`). */
export const SCRATCH_ROOT = "cypher-scratch";

/** A chat id the engine accepts as a directory name (proto `valid_scratch_chat_id`). */
function validChatId(id: string): boolean {
  return id.length > 0 && id.length <= 64 && /^[A-Za-z0-9-]+$/.test(id);
}

/** A sanitized org/user/profile path segment (engine `profile.rs` `sanitize_path_id`, or `local`). */
function validStoreSegment(segment: string): boolean {
  return segment.length > 0 && segment.length <= 128 && segment !== "." && segment !== ".." && /^[A-Za-z0-9._-]+$/.test(segment);
}

/** A bot id as a directory name (UUIDv4 in production; alphanumeric, `-` and `_` in fixtures). */
function validBotId(id: string): boolean {
  return id.length > 0 && id.length <= 64 && /^[A-Za-z0-9_-]+$/.test(id);
}

/** A memory store id (`crates/proto/src/memory.rs` `MemoryScope::store_id`: `mem-<kind>-…`). */
function validMemoryStoreId(id: string): boolean {
  return id.length > 4 && id.length <= 128 && /^mem-[A-Za-z0-9_-]+$/.test(id);
}

/**
 * Extract `<id>` when `path` has Cypher's store-scoped internal folder shape:
 * `<data>/orgs/<org>/<user>/<kind>/<id>` or `<data>/profiles/<name>/<kind>/<id>`.
 * Requires an absolute (`/…`) or home-relative (`~/…`) path with a non-empty `<data>` prefix
 * and no `.`/`..` traversal segments.
 */
function storeFolderId(path: string, kind: "bots" | "memory", validId: (id: string) => boolean): string | undefined {
  const trimmed = path.replace(/[/\\]+$/, "");
  let rest: string;
  let prefixMin: number;
  if (trimmed.startsWith("/")) {
    rest = trimmed.slice(1);
    prefixMin = 1;
  } else if (trimmed.startsWith("~/")) {
    rest = trimmed.slice(2);
    // `~` itself is already a root prefix, so `~/orgs/…` or `~/.cypher/orgs/…` both qualify.
    prefixMin = 0;
  } else {
    return undefined;
  }
  const parts = rest.split("/");
  if (parts.some((part) => part === "" || part === "." || part === "..")) return undefined;
  const n = parts.length;
  // `<data>/orgs/<org>/<user>/<kind>/<id>`
  if (
    n >= prefixMin + 5 &&
    parts[n - 5] === "orgs" &&
    parts[n - 2] === kind &&
    validStoreSegment(parts[n - 4]) &&
    validStoreSegment(parts[n - 3]) &&
    validId(parts[n - 1])
  ) {
    return parts[n - 1];
  }
  // `<data>/profiles/<name>/<kind>/<id>`
  if (
    n >= prefixMin + 4 &&
    parts[n - 4] === "profiles" &&
    parts[n - 2] === kind &&
    validStoreSegment(parts[n - 3]) &&
    validId(parts[n - 1])
  ) {
    return parts[n - 1];
  }
  return undefined;
}

/** The chat id a scratch folder was minted for, when `path` has the scratch shape; undefined otherwise (proto `scratch_chat_id`). */
export function scratchChatId(path: string): string | undefined {
  const trimmed = path.replace(/[/\\]+$/, "");
  const cut = trimmed.lastIndexOf("/");
  if (cut < 0) return undefined;
  const id = trimmed.slice(cut + 1);
  const parent = trimmed.slice(0, cut);
  const rootCut = parent.lastIndexOf("/");
  if (rootCut < 0) return undefined;
  return parent.slice(rootCut + 1) === SCRATCH_ROOT && validChatId(id) ? id : undefined;
}

/** Whether `path` is a quick chat's scratch folder (any chat's: a subagent runs in its parent's). */
export function isScratchFolder(path: string): boolean {
  return scratchChatId(path) !== undefined;
}

/** The bot id a workspace bot folder was minted for when `path` matches Cypher's bot-folder shape; undefined otherwise. */
export function workspaceBotId(path: string): string | undefined {
  return storeFolderId(path, "bots", validBotId);
}

/** Whether `path` matches Cypher's workspace bot-folder shape (`…/orgs/<o>/<u>/bots/<id>` or `…/profiles/<n>/bots/<id>`). */
export function isWorkspaceBotFolder(path: string): boolean {
  return workspaceBotId(path) !== undefined;
}

/** The store id a memory-pass folder was minted for when `path` matches Cypher's memory-pass folder shape; undefined otherwise. */
export function memoryPassStoreId(path: string): string | undefined {
  return storeFolderId(path, "memory", validMemoryStoreId);
}

/** Whether `path` matches Cypher's memory-pass folder shape (`…/orgs/<o>/<u>/memory/mem-…` or `…/profiles/<n>/memory/mem-…`). */
export function isMemoryPassFolder(path: string): boolean {
  return memoryPassStoreId(path) !== undefined;
}
