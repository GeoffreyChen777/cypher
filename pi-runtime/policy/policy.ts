/**
 * Zone × capability → decision. Grants are checked by the caller; this only
 * answers what the level says and which approval mode an elevation uses.
 */

import { ACCESS_CAPS, approvalMode } from "./config.ts";
import type { ApprovalMode, Capability, LevelName, PermissionsConfig } from "./config.ts";
import type { Classification } from "./paths.ts";

export type Verdict =
  | { kind: "allow" }
  | { kind: "deny"; reason: string }
  | { kind: "elevate"; key: string; mode: ApprovalMode };

const RANK = { allow: 0, elevate: 1, deny: 2 } as const;

export function decide(
  config: PermissionsConfig,
  level: LevelName,
  classification: Classification,
  capability: Capability,
): Verdict {
  if (level === "full-access") return { kind: "allow" };
  const { zone, guard } = classification;
  const access = config.access ? ACCESS_CAPS[config.access] : undefined;
  // A read-only subagent still writes scratch space (temp dirs), as its sandbox lets bash.
  if (access?.scratchWrite && capability === "write" && classification.scratch && !guard) return { kind: "allow" };
  let decision = config.levels[level][zone][capability];
  let key = `${zone}.${capability}`;
  if (capability === "write" && guard && zone !== "sensitive") {
    if (RANK[decision] <= RANK.elevate) {
      decision = "elevate";
      key = guard === "self" ? "self.write" : "protected.write";
    }
  }
  if (decision === "allow") return { kind: "allow" };
  if (decision === "deny") {
    if (access && capability === "write") return { kind: "deny", reason: `${describe(classification)} is not writable: ${access.reason}` };
    return { kind: "deny", reason: `${describe(classification)} is not ${capability === "read" ? "readable" : "writable"} at the ${level} level` };
  }
  const mode = approvalMode(config, key);
  if (mode === "deny") {
    return { kind: "deny", reason: `${describe(classification)}: ${capability} access is set to always deny` };
  }
  return { kind: "elevate", key, mode };
}

export function describe(classification: Classification): string {
  const { path, zone, guard } = classification;
  if (zone === "sensitive") return `${path} (sensitive)`;
  if (guard === "self") return `${path} (Cypher's own data)`;
  if (guard === "protected") return `${path} (protected: a write here runs code later)`;
  if (classification.scratch) return `${path} (scratch space)`;
  return `${path} (${zone === "workspace" ? "inside" : "outside"} the project folders)`;
}
