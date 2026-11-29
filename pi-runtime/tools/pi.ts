/**
 * The Pi adapter of the shared tool module (docs/design/runtimes.md §6.1):
 * registers each descriptor with Pi's `registerTool`, exactly as Pi's own
 * definition plus Cypher's overrides (tools/fixtures/pi-registrations-*.json
 * holds what Pi received before the module existed; the staged test compares).
 * The handler gets the call's signal, Pi's `onUpdate` as `progress`, the
 * `toolCallId` and the chat that `chatOf` builds from Pi's `ExtensionContext`.
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

import { modelFacing, offeredOn } from "./tool.ts";
import type { CypherTool } from "./tool.ts";

export function registerPiTools<Chat>(pi: ExtensionAPI, tools: readonly CypherTool<any, Chat>[], chatOf: (ctx: ExtensionContext) => Chat): void {
  for (const tool of tools) {
    if (!offeredOn(tool, "pi")) continue;
    pi.registerTool({
      ...tool.pi,
      ...modelFacing(tool),
      async execute(id: string, params: unknown, signal: AbortSignal | undefined, onUpdate: ((update: any) => void) | undefined, ctx: ExtensionContext) {
        return tool.handler(params, { signal, progress: onUpdate, toolUseId: id, chat: chatOf(ctx) }) as never;
      },
    } as never);
  }
}
