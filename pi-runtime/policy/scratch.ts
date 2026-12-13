/**
 * Quick chats' scratch folders, as the engine mints them: `<temp>/cypher-scratch/<chat id>`
 * (crates/proto/src/scratch.rs `scratch_dir`). The folder shape IS the identity — the engine sends no
 * separate flag, and every client reads a quick chat from its cwd the same way — so the policy uses the
 * same rule: the parent folder is named `cypher-scratch` and the last part is a chat id (the characters a
 * client-minted id uses, at most 64). One table for every side: protocol/vectors/scratch-folder-v1.json,
 * read by the proto crate, the iOS app and this module's test.
 */

/** The directory under the host's temp dir that holds every scratch folder (proto `SCRATCH_ROOT`). */
export const SCRATCH_ROOT = "cypher-scratch";

/** A chat id the engine accepts as a directory name (proto `valid_scratch_chat_id`). */
function validChatId(id: string): boolean {
  return id.length > 0 && id.length <= 64 && /^[A-Za-z0-9-]+$/.test(id);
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
