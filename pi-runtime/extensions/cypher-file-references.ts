/**
 * File references: Cypher's default instructions for how a model writes the
 * files it mentions — inline code, relative to the working directory, with
 * an optional `:42` or `:42-58` line suffix. The desktop transcript turns
 * exactly that shape into a chip that previews and opens the file
 * (crates/ui/src/markdown/code_ref.rs), so a reply that follows it links
 * every file it names; one that writes bare names or paths relative to some
 * other folder leaves the app guessing.
 *
 * The block goes at the front of Pi's appended system prompt (the
 * `<addendum>` section) on every turn, ahead of the user's own
 * `APPEND_SYSTEM.md` text, which it never writes to. Of the places an
 * extension can reach, the addendum is the one every model gets:
 * - it keeps its place in the prompt, where a custom section would not —
 *   a transcript replays sections in the order they first appeared, which a
 *   section first added to an older session could disturb;
 * - it is rendered when a subagent replaces the base prompt (Pi's own rules
 *   section is not).
 * The text never changes, so the prompt stays cache-stable across turns. Claude chats get the
 * same block from the driver (features/prompt-blocks.ts `claudeAppend`).
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

import { withFileReferences } from "../features/prompt-blocks.ts";

// The text lives in the prompt-block builder both runtimes use (docs/design/commands.md §1.2);
// the names stay exported from here, where the tests and older imports find them.
export { FILE_REFERENCES, withFileReferences } from "../features/prompt-blocks.ts";

export default function fileReferences(pi: ExtensionAPI) {
  pi.on("before_agent_start", (event) => {
    const options = event.systemPromptOptions;
    options.appendSystemPrompt = withFileReferences(options.appendSystemPrompt ?? "");
  });
}
