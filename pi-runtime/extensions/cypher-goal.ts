/**
 * The goal tools on Pi (docs/design/commands.md §3.4): the Pi adapter of `../tools/goal.ts`.
 * `/goal` itself, its state, continuations, limits and waits are the engine's; this extension
 * only registers `goal_complete`, `goal_blocked` and `goal_wait`, whose calls go to the engine
 * (`GoalTool`). An accepted call ends the turn (`terminate`), as pi-goal's did.
 *
 * It replaces `@narumitw/pi-goal` 0.55.0 (dropped from the Runtime; the engine's Runtime prune
 * removes it from `settings.json`, so no Pi loads both).
 */
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

import { goalTools } from "../tools/goal.ts";
import { registerPiTools } from "../tools/pi.ts";
import { sessionEnv } from "../session-context.ts";

export default function cypherGoal(pi: ExtensionAPI): void {
  registerPiTools(pi, goalTools({ terminate: true, env: sessionEnv() }), () => undefined);
}
