/**
 * Shared loader for app-shipped Cypher tool descriptors (`BOT_TOOL_DESCRIPTORS`,
 * `MEMORY_TOOL_DESCRIPTORS`, `DESKTOP_TOOL_DESCRIPTORS`; docs/design/runtimes.md §6.1).
 *
 * Used by both `claude-driver/runtime.ts` and `agy-driver/runtime.ts` so every
 * app-shipped tool module is loaded with identical validation and error handling.
 */
import { pathToFileURL } from "node:url";

import type { CypherTool } from "./tool.ts";

export interface AppToolModules {
  botToolsModule?: string | null;
  memoryToolsModule?: string | null;
  desktopToolsModule?: string | null;
  /** Computer Use tool mode: `"direct"` (default: 4 `desktop_*` tools) or `"run"` (Mode B: `desktop_run` only). */
  desktopMode?: "direct" | "run" | null;
}

/** Descriptors an app-shipped file exports (`BOT_TOOL_DESCRIPTORS`, `MEMORY_TOOL_DESCRIPTORS`, `DESKTOP_TOOL_DESCRIPTORS`, `DESKTOP_RUN_TOOL_DESCRIPTORS`). */
export async function descriptorsFrom(module: string | null | undefined, name: string): Promise<CypherTool<any, any>[]> {
  if (!module) return [];
  const loaded = await import(pathToFileURL(module).href);
  const list = loaded[name];
  if (!Array.isArray(list)) throw new Error(`${module} exports no ${name}`);
  return list;
}

/** Load every app-shipped tool descriptor list configured for a run. */
export async function loadAppToolDescriptors(modules: AppToolModules): Promise<CypherTool<any, any>[]> {
  const mode =
    modules.desktopMode === "run" || modules.desktopMode === "direct"
      ? modules.desktopMode
      : process.env.CYPHER_DESKTOP_CONTROL?.trim().toLowerCase() === "run"
        ? "run"
        : "direct";
  const desktopExport = mode === "run" ? "DESKTOP_RUN_TOOL_DESCRIPTORS" : "DESKTOP_TOOL_DESCRIPTORS";
  return [
    ...(await descriptorsFrom(modules.botToolsModule, "BOT_TOOL_DESCRIPTORS")),
    ...(await descriptorsFrom(modules.memoryToolsModule, "MEMORY_TOOL_DESCRIPTORS")),
    ...(await descriptorsFrom(modules.desktopToolsModule, desktopExport)),
  ];
}
