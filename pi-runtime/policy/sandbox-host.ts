/**
 * Why Landstrip cannot sandbox on this host, and the one command that fixes it
 * when there is one (docs/development/linux-userns-sandbox.md).
 *
 * Since Landstrip 0.20 (upstream commit 561a818, "Isolate sandboxed processes in
 * user and PID namespaces") every Linux launch, `doctor`'s probe included, runs in
 * new user, PID and mount namespaces and fails closed without them. Ubuntu 23.10+
 * sets `kernel.apparmor_restrict_unprivileged_userns=1`: an unconfined program that
 * creates a user namespace is moved to the `unprivileged_userns` profile, which has
 * no capabilities there, so writing `/proc/self/setgroups` fails ("deny namespace
 * setgroups: Permission denied (os error 13)"). Ubuntu's supported way out is an
 * AppArmor profile for the one binary with the `userns` rule, as it ships for
 * browsers in /etc/apparmor.d; the restriction stays on for everything else.
 *
 * The reason comes from a table of host facts (sysctl files any user can read) and
 * the stage `doctor` failed in, never from one error string. The engine keeps the
 * same table (crates/engine/src/pi/sandbox_host.rs); protocol/vectors/sandbox-host-v1.json
 * holds the cases both sides pass, and the problem's JSON shape the phone decodes.
 */

import { readFileSync } from "node:fs";

export type SandboxReason = "userns-apparmor" | "userns-disabled" | "userns-blocked" | "landlock" | "other";

/** What the host says about user namespaces: each sysctl's trimmed text, absent when unreadable. */
export interface HostFacts {
  platform: string;
  /** `kernel.apparmor_restrict_unprivileged_userns` (Ubuntu 23.10+). */
  restrictUserns?: string;
  /** `user.max_user_namespaces`. */
  maxUserNamespaces?: string;
  /** `kernel.unprivileged_userns_clone` (Debian's switch). */
  unprivilegedUsernsClone?: string;
}

export interface SandboxProblem {
  reason: SandboxReason;
  /** One or two sentences: exactly why this host can't sandbox. */
  why: string;
  /** One line to paste in a terminal (needs sudo once); absent when no scoped fix exists. */
  command?: string;
  /**
   * The one line that turns user namespaces back on where this system turns them off
   * (`userns-disabled`): a sysctl for the whole system, every program and not only Landstrip,
   * which Settings labels as such. Its own field, so a client that only knows `command` (whose
   * words promise a fix scoped to Landstrip) shows nothing rather than that.
   */
  systemCommand?: string;
}

/** The stage of a failed `doctor` that needed a user namespace (namespace.rs's contexts). */
const NAMESPACE_STAGE = /namespace|setgroups|uid_map|gid_map/i;
const LANDLOCK_STAGE = /landlock/i;

interface Row {
  reason: SandboxReason;
  stage: RegExp;
  /** Every listed fact must read exactly this. */
  facts?: Partial<Record<Exclude<keyof HostFacts, "platform">, string>>;
}

/** First match wins; Linux only (other platforms read `other`). */
const ROWS: readonly Row[] = [
  { reason: "userns-apparmor", stage: NAMESPACE_STAGE, facts: { restrictUserns: "1" } },
  { reason: "userns-disabled", stage: NAMESPACE_STAGE, facts: { maxUserNamespaces: "0" } },
  { reason: "userns-disabled", stage: NAMESPACE_STAGE, facts: { unprivilegedUsernsClone: "0" } },
  { reason: "userns-blocked", stage: NAMESPACE_STAGE },
  { reason: "landlock", stage: LANDLOCK_STAGE },
];

const WHY: Record<SandboxReason, (error: string) => string> = {
  "userns-apparmor": () =>
    "Ubuntu's AppArmor setting kernel.apparmor_restrict_unprivileged_userns=1 keeps programs from using user namespaces, which Landstrip's sandbox needs.",
  "userns-disabled": () =>
    "This system turns user namespaces off (user.max_user_namespaces=0 or kernel.unprivileged_userns_clone=0), and Landstrip's sandbox needs them. Only an administrator can turn them on, for the whole system.",
  "userns-blocked": (error) => `Landstrip's sandbox could not create a user namespace here, for example inside a container that forbids it (${error}).`,
  landlock: (error) => `This kernel's Landlock is missing or too old for Landstrip, which needs Landlock ABI 6 (Linux 6.12 or newer) (${error}).`,
  other: (error) => `${error}.`,
};

/**
 * The system-wide switches that turn user namespaces off: the fact, its sysctl key, the value
 * that is off and the value that turns it back on (`user.max_user_namespaces`: 15000, the value
 * Red Hat documents for turning them back on; Debian's `kernel.unprivileged_userns_clone`: 1).
 */
const SWITCHES: readonly { fact: "maxUserNamespaces" | "unprivilegedUsernsClone"; key: string; off: string; on: string }[] = [
  { fact: "maxUserNamespaces", key: "user.max_user_namespaces", off: "0", on: "15000" },
  { fact: "unprivilegedUsernsClone", key: "kernel.unprivileged_userns_clone", off: "0", on: "1" },
];

/** Where `sysctlCommand` writes its settings, so they hold after a reboot. */
export const SYSCTL_FILE = "/etc/sysctl.d/99-cypher-userns.conf";

/** One line that turns on every switch that reads off here, for good; undefined when none does. */
export function sysctlCommand(facts: HostFacts): string | undefined {
  const lines = SWITCHES.filter((s) => facts[s.fact] === s.off).map((s) => `'${s.key}=${s.on}'`);
  if (lines.length === 0) return undefined;
  return `printf '%s\\n' ${lines.join(" ")} | sudo tee ${SYSCTL_FILE} >/dev/null && sudo sysctl -p ${SYSCTL_FILE}`;
}

/** Why `doctor` failed here, and the fix command when the reason has a scoped one. */
export function sandboxProblem(error: string | undefined, facts: HostFacts, binary?: string): SandboxProblem {
  const said = (error ?? "").trim().replace(/\.$/, "") || "the OS sandbox does not work";
  const row =
    facts.platform === "linux"
      ? ROWS.find((row) => row.stage.test(said) && Object.entries(row.facts ?? {}).every(([key, want]) => facts[key as keyof HostFacts] === want))
      : undefined;
  const reason = row?.reason ?? "other";
  const command = reason === "userns-apparmor" && binary ? apparmorCommand(binary) : undefined;
  const systemCommand = reason === "userns-disabled" ? sysctlCommand(facts) : undefined;
  return { reason, why: WHY[reason](said), ...(command ? { command } : {}), ...(systemCommand ? { systemCommand } : {}) };
}

/** Reads the facts on this host; a missing file is an absent fact. */
export function readHostFacts(platform: string = process.platform): HostFacts {
  const read = (path: string) => {
    try {
      return readFileSync(path, "utf8").trim() || undefined;
    } catch {
      return undefined;
    }
  };
  if (platform !== "linux") return { platform };
  const facts: HostFacts = { platform };
  const restrictUserns = read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns");
  const maxUserNamespaces = read("/proc/sys/user/max_user_namespaces");
  const unprivilegedUsernsClone = read("/proc/sys/kernel/unprivileged_userns_clone");
  if (restrictUserns !== undefined) facts.restrictUserns = restrictUserns;
  if (maxUserNamespaces !== undefined) facts.maxUserNamespaces = maxUserNamespaces;
  if (unprivilegedUsernsClone !== undefined) facts.unprivilegedUsernsClone = unprivilegedUsernsClone;
  return facts;
}

/** Characters a path may have to go into both a quoted AppArmor rule and a single-quoted shell word. */
const SAFE_PATH = /^\/[A-Za-z0-9._@+=:/ -]*$/;

/**
 * The AppArmor attachment for a Landstrip binary: its real path, with the version folder of a
 * Runtime install (`…/pi-runtime/versions/<version>/…`) as `*` so the profile still attaches after
 * a Runtime update. Undefined for a path the profile can't name safely.
 */
export function apparmorAttachment(binary: string): string | undefined {
  if (!SAFE_PATH.test(binary) || binary.split("/").some((part) => part === "." || part === "..")) return undefined;
  const parts = binary.split("/");
  for (let index = 1; index + 2 < parts.length; index++) {
    if (parts[index - 1] === "pi-runtime" && parts[index] === "versions") parts[index + 1] = "*";
  }
  return parts.join("/");
}

/** The profile's name: `cypher-landstrip-` and the attachment's FNV-1a 32-bit hash, so data dirs don't collide. */
export function apparmorProfileName(attachment: string): string {
  let hash = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(attachment)) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `cypher-landstrip-${hash.toString(16).padStart(8, "0")}`;
}

/**
 * One line that installs and loads the scoped profile: `userns` for this binary only, otherwise
 * unconfined (Ubuntu's browser profiles have the same shape). Persistent: AppArmor loads every
 * profile in /etc/apparmor.d at boot.
 */
export function apparmorCommand(binary: string): string | undefined {
  const attachment = apparmorAttachment(binary);
  if (!attachment) return undefined;
  const name = apparmorProfileName(attachment);
  const lines = ["abi <abi/4.0>,", "include <tunables/global>", `profile ${name} "${attachment}" flags=(unconfined) {`, "  userns,", "}"];
  return `printf '%s\\n' ${lines.map((line) => `'${line}'`).join(" ")} | sudo tee /etc/apparmor.d/${name} >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/${name}`;
}

/** Above the command (the vector's `display.fixLead`, shared with Settings on the desktop and the phone). */
export const FIX_LEAD = "Run this once in a terminal (it needs sudo). It lets only Cypher's Landstrip use user namespaces; the restriction stays on for everything else.";

/** Above a system-wide command (`userns-disabled`; the vector's `display.fixLeadSystem`). */
export const FIX_LEAD_SYSTEM =
  "This changes a setting for the whole system: user namespaces go on for every program on this computer, not only Cypher's sandbox. If that is acceptable here, run this once in a terminal (it needs sudo).";

/** What a chat says after the command: how to re-check. */
export const RECHECK = "After it has run, use Check again in Settings → Permissions; chats started from then on are sandboxed.";
