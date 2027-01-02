/**
 * agy's own slash commands (1.5.25 `available_commands_update`, docs/design/antigravity.md §Q6)
 * against Cypher's ONE command table (owner decision d-22766745f5: Cypher owns the `/` menu) and
 * the tool split (docs/development/agy-tool-split.md). One row per command, three columns:
 *
 * - `offered`: agy runs it in a Cypher chat. `/compact` and `/usage` (passed through as a prompt; the
 *   Rust harness's `agy::AGY_COMMANDS` start config `nativeCommands` must name exactly these, and
 *   the engine's table lists them as `agy:compact` and `agy:usage`, commands-v1.json). Every other
 *   one is refused when typed and named in the prompt line as "not here".
 * - `shared`: Cypher's table has a command of the same name, so the user does have `/<name>` in
 *   Cypher (Cypher's, not agy's): `/compact`, `/usage`, and `/goal` (the engine's goal, commands.md
 *   §3; agy's own `/goal` never runs). These may be mentioned; the mapper's command list keeps them.
 * - `instead`: what Cypher has for it, said when the user types it and in the prompt line.
 *
 * A command agy announces later that has no row is hidden and refused like an unshared row.
 */
import { AGY_CYPHER_PREFIX } from "./tool-kinds.ts";

export type AgyCommandRow = { offered: boolean; shared: boolean; instead: string };

export const AGY_COMMAND_TABLE: Record<string, AgyCommandRow> = {
  compact: { offered: true, shared: true, instead: "" },
  usage: { offered: true, shared: true, instead: "" },
  goal: { offered: false, shared: true, instead: "Cypher's own /goal runs here instead." },
  schedule: { offered: false, shared: false, instead: "Timed and recurring work is a Cypher routine, created in a Cypher workspace." },
  browser: { offered: false, shared: false, instead: "There is no browser agent in Cypher's Antigravity chats." },
  plan: { offered: false, shared: false, instead: "Ask for a plan in a message instead." },
  "grill-me": { offered: false, shared: false, instead: "Ask for an interview in a message instead." },
  learn: { offered: false, shared: false, instead: "Cypher keeps its own memory." },
  "agy-customizations": { offered: false, shared: false, instead: "Antigravity's customizations are not used in Cypher." },
  "antigravity-guide": { offered: false, shared: false, instead: "" },
  "run-workflow": { offered: false, shared: false, instead: "Cypher's subagents do parallel work." },
  swarm: { offered: false, shared: false, instead: "Cypher's subagents do parallel work." },
};

/** Every agy command name Cypher knows (the driver adds agy's later list to it). */
export const AGY_COMMANDS = Object.keys(AGY_COMMAND_TABLE);

/** The agy commands Cypher offers (passed through to agy). */
export const AGY_OFFERED_COMMANDS = AGY_COMMANDS.filter((name) => AGY_COMMAND_TABLE[name]!.offered);

/** The agy commands that are also Cypher commands, in Cypher's table order (commands-v1.json): the mapper's command list. */
export const AGY_SHARED_COMMANDS = ["compact", "usage", "goal"].filter((name) => AGY_COMMAND_TABLE[name]?.shared);

/** What the user reads when they type an agy command Cypher doesn't run. */
export function refusedCommandText(name: string): string {
  const instead = AGY_COMMAND_TABLE[name]?.instead;
  return `/${name} is an Antigravity command Cypher doesn't run.${instead ? ` ${instead}` : ""}`;
}

/**
 * The prompt line that keeps the model from suggesting agy's commands that do not exist in Cypher
 * (live 2026-12-11: the model told the owner to use `/schedule`). Names every unshared,
 * not-offered command (and any later one agy announced).
 */
export function commandsNote(known: Iterable<string> = AGY_COMMANDS, prefix: string = AGY_CYPHER_PREFIX): string {
  const hidden = [...new Set(known)].filter((name) => !AGY_COMMAND_TABLE[name]?.offered && !AGY_COMMAND_TABLE[name]?.shared);
  if (!hidden.length) return "";
  return `Antigravity's slash commands ${hidden.map((name) => `/${name}`).join(", ")} do not exist in Cypher: never suggest them to the user (the user's commands are Cypher's \`/\` menu). For tools Cypher provides, use the ${prefix}* tools.`;
}
