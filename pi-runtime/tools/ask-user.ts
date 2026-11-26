/**
 * `ask_user` as a shared descriptor (docs/design/runtimes.md §6.1). On Pi the
 * tool stays pi-ask-user's own registration, untouched: its handler is a whole
 * dialog on Pi's `ctx.ui` (custom TUI, RPC fallback, comments), so wrapping it
 * would only re-plumb Pi into Pi. What the Claude runtime needs from it is
 * what the model sees — name, description, schema, prompt text, exposure —
 * taken here from pi-ask-user's own definition so the two cannot drift; the
 * handler (an `InputRequested` through the engine, as Pi's RPC dialog does)
 * is written in phase 2.
 */
import { fromPiDefinition } from "./tool.ts";
import type { CypherTool } from "./tool.ts";

type PiDefinition = Parameters<typeof fromPiDefinition>[0] & { exposure?: "model-only" };

/** The descriptor for the `ask_user` definition pi-ask-user registers (`registered`). */
export function askUserTool(registered: PiDefinition): CypherTool<unknown, unknown> {
  return fromPiDefinition(registered, {
    ...(registered.exposure ? { exposure: registered.exposure } : {}),
    async handler() {
      // The Claude runtime offers its own (claude-driver/ask-user.ts: pi-ask-user's definition is TypeScript
      // inside node_modules, which Node does not strip, so the driver cannot load it to wrap it).
      throw new Error("ask_user is registered by pi-ask-user on Pi; the Claude runtime uses claude-driver/ask-user.ts.");
    },
  });
}
