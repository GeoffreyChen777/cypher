/**
 * `ask_user` on Pi (docs/design/commands.md §4): the Pi adapter of `../tools/ask-user.ts`, in
 * place of the `pi-ask-user` 0.17.2 package of Runtimes up to 1.5.2.6 (the engine's Runtime
 * prune drops it from `settings.json`, so no Pi registers two). The dialogs are Pi's `ctx.ui`
 * `select`/`input`, which a Cypher-hosted Pi sends as `extension_ui_request`s the harness turns
 * into the engine's questions (crates/harness/src/pi/session/ui.rs) — the path pi-ask-user took.
 *
 * pi-ask-user also shipped the `ask-user` skill; it ships unchanged under the Runtime's
 * `skills/ask-user/` and is offered here through `resources_discover`, so Pi chats keep
 * `/skill:ask-user` and the skill's line in the prompt.
 */
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

import { askUserTool } from "../tools/ask-user.ts";
import type { AskUserChat } from "../tools/ask-user.ts";
import { registerPiTools } from "../tools/pi.ts";
import { currentSessionContext, sessionEnv } from "../session-context.ts";

/** The Runtime's `skills/` (beside `extensions/`, as in the source tree). */
export const SKILLS_DIR = join(dirname(fileURLToPath(import.meta.url)), "..", "skills");

export default function cypherAskUser(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionContext();
  const env = sessionEnv(sessionCtx);
  registerPiTools<AskUserChat>(pi, [askUserTool()], (ctx) => ({
    dialogs: () => ctx.ui as never,
    hasUI: Boolean(ctx.hasUI && ctx.ui),
    ...(sessionCtx?.agentDir ? { agentDir: sessionCtx.agentDir } : {}),
    env,
  }));
  pi.on("resources_discover", () => (existsSync(join(SKILLS_DIR, "ask-user", "SKILL.md")) ? { skillPaths: [join(SKILLS_DIR, "ask-user")] } : {}));
}
