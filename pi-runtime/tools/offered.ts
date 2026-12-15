/**
 * Which of Cypher's checked tools a chat is offered: one rule for every runtime (permission-runtime-gaps item 6).
 * Pure (no package imports), so the unit suites test it without an install; tools/checked-tools.ts
 * `offeredCheckedTools` applies it to the tools themselves.
 *
 * With permission control off nothing denies a file tool, so nothing would call `request_permission`: it is not
 * offered. Pi registers none of the checked tools then (extensions/cypher-permissions.ts returns before
 * registering, and Pi's own tools run); the Claude and Antigravity drivers run Cypher's checked tools either way
 * (unchecked when off), less this one.
 */

/** The tool a file-tool denial points the agent to. */
export const PERMISSION_TOOL = "request_permission";

/** Whether a checked tool named `name` is offered, with permission control on or off. */
export function offersCheckedTool(name: string, controlEnabled: boolean): boolean {
  return controlEnabled || name !== PERMISSION_TOOL;
}
