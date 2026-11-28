/**
 * Cypher's prompt blocks, one builder for both runtimes (docs/design/commands.md §1.2, step 5):
 * what every model in a Cypher chat is told about the app it writes for, whichever runtime runs
 * the chat.
 *
 * - `FILE_REFERENCES`: how to write the files a reply mentions (the desktop turns exactly that
 *   shape into a chip, crates/ui/src/markdown/code_ref.rs). Pi gets it from the Runtime's
 *   `extensions/cypher-file-references.ts`, which re-exports it from here.
 * - The chat-rendering block and the `/explain` tracking block ship with the app
 *   (crates/harness/src/pi/chat-rendering.ts, explain.ts): the engine loads them into every Pi
 *   with `-e` and names the same files to the Claude driver (start config
 *   `chatRenderingModule`, `explainModule`), so each text exists once.
 * - The project's context files (`AGENTS.md`/`CLAUDE.md`): Pi renders them as its
 *   `<project_context>` section from Pi's own loader (patched to the cwd only,
 *   patches/pi-coding-agent-cwd-context-files.mjs); `projectContext` is that section's text, for
 *   the Claude driver, which runs Claude Code with `settingSources: []` (no CLAUDE.md of its own).
 *
 * `claudeAppend` is the Claude chat's `systemPrompt.append`, in Pi's order: Pi's addendum is the
 * file references, the chat-rendering block, the owner's prompt (or a profile's) and the memory
 * section, then the explainer's block when it is on; its project context follows the addendum.
 * The tool notes and the delegation section, which Pi carries in its own tool and rules
 * sections, come after the owner's text. Every part is fixed for the session's start, so the
 * prompt is byte-stable across turns (and Claude Code keeps it for the session's resumes).
 */

export const FILE_REFERENCES = `<file_references>
When your reply mentions a file, write its path as inline code; the user's app turns it into a link that previews and opens the file.
- A file: \`src/app/main.py\`. Specific lines: \`src/app/main.py:42\` or \`src/app/main.py:42-58\`. A folder: \`src/app/\`.
- Paths are relative to your working directory; use an absolute path only for a file outside it.
- Write the whole path every time, also when you mention the same file again: never just the file name, never a path relative to some other folder.
- One path per inline code span, with nothing else in it. Give lines only as the \`:42\` or \`:42-58\` suffix, not as "line 42", \`#L42\` or a Markdown link.
- This is for files and folders that exist or that you created. Commands, identifiers, globs, and example or placeholder paths stay ordinary inline code.
</file_references>`;

/** The appended prompt with the file references in front of the user's text (Pi's addendum). */
export function withFileReferences(append: string): string {
  if (append.includes(FILE_REFERENCES)) return append;
  const own = append.trim();
  return own ? `${FILE_REFERENCES}\n\n${own}` : FILE_REFERENCES;
}

/** One context file as Pi's loader returns it (`loadProjectContextFiles`). */
export type ContextFile = { path: string; content: string };

/** Pi's `<project_context>` section for these files (system-prompt.js `renderProjectContext`); empty without any. */
export function projectContext(files: readonly ContextFile[]): string {
  if (!files.length) return "";
  const body = [
    "Project-specific instructions and guidelines:",
    ...files.map(({ path, content }) => `<project_instructions path="${path}">\n${content}\n</project_instructions>`),
  ].join("\n\n");
  return `<project_context>\n${body}\n</project_context>`;
}

/** The parts of a Claude chat's appended prompt (each optional; empty parts are left out). */
export interface ClaudePromptParts {
  /** The chat-rendering block (the app's chat-rendering.ts `CHAT_RENDERING`). */
  chatRendering?: string;
  /** The owner's prompt or a profile's, with the memory section (Rust's `appended_prompt_with_owner`). */
  own?: string | null;
  /** The Cypher tools' prompt notes (tools/sdk.ts `promptAddendum`). */
  toolNotes?: string;
  /** The subagents' delegation section. */
  delegation?: string;
  /** The `/explain` tracking block, when the explainer is on at the start. */
  explain?: string;
  /** The project's context files. */
  contextFiles?: readonly ContextFile[];
}

/** A Claude chat's `systemPrompt.append` (see the header for the order). */
export function claudeAppend(parts: ClaudePromptParts): string {
  return [
    FILE_REFERENCES,
    parts.chatRendering,
    parts.own?.trim(),
    parts.toolNotes,
    parts.delegation,
    parts.explain,
    projectContext(parts.contextFiles ?? []),
  ]
    .filter((part): part is string => typeof part === "string" && part.trim() !== "")
    .join("\n\n");
}
