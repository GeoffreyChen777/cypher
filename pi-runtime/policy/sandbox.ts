/**
 * Landstrip: OS-level sandboxing for AI bash commands and the ripgrep behind
 * `grep` (Seatbelt on macOS, Landlock + seccomp on Linux).
 *
 * Every launch gets a policy compiled from the level, the zones and the
 * grants that apply to that one command. Reads stay open (`allowRead: ["/"]`)
 * and sensitive files are denied by exact path: a `denyRead` without the `/`
 * allow makes Landstrip enumerate every sibling at launch, so a file the
 * command creates afterwards would be unreadable to it.
 *
 * A denied path inside a writable root also gets each of its ancestors below
 * that root denied as a single entry (a one-character class turns the path
 * into an anchored pattern that matches the directory entry, not its
 * contents). Without that, `mv sub sub2 && cat sub2/.env` or renaming `.git`
 * would move a protected file out from under its rule.
 */

import { spawnSync } from "node:child_process";
import { lookup } from "node:dns/promises";
import { BlockList, isIP } from "node:net";
import { existsSync, mkdtempSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { hostEnv } from "./host.ts";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { globToRegExp } from "./glob.ts";
import { grantCovers } from "./grants.ts";
import type { Grant } from "./grants.ts";
import type { LevelName, PermissionsConfig } from "./config.ts";
import { expandHome, isUnder } from "./paths.ts";
import { readHostFacts, sandboxProblem } from "./sandbox-host.ts";
import type { HostFacts, SandboxProblem } from "./sandbox-host.ts";

export interface LandstripStatus {
  available: boolean;
  binary?: string;
  implementation?: string;
  error?: string;
  /** When not available: why, from the host's facts, and the fix command if one is scoped (sandbox-host.ts). */
  problem?: SandboxProblem;
}

let cachedStatus: LandstripStatus | undefined;

function landstripModule(): { binaryPath(): string } {
  return requireLandstrip("@landstrip/landstrip") as { binaryPath(): string };
}

export interface FilterProxy {
  port: number;
  stop(): Promise<void>;
}

/**
 * Landstrip's domain-filtering HTTP(S) proxy, refusing private and loopback
 * destinations.
 *
 * Up to Landstrip 0.18.38 the proxy shipped in `@landstrip/landstrip` and
 * refused them itself. It now lives in `@landstrip/landstrip-api` (0.18.39
 * split the packages), whose proxy connects to whatever a host resolves to, so
 * the refusal is kept here: after the domain gate says yes, a host that is, or
 * resolves to, a non-public address is refused, as before.
 */
export function startFilterProxy(options: { isDomainAllowed(domain: string): boolean | Promise<boolean>; authorization: string }): Promise<FilterProxy> {
  const proxy = requireLandstrip("@landstrip/landstrip-api/proxy") as {
    startFilterProxy(options: { isDomainAllowed(domain: string): boolean | Promise<boolean>; authorization?: string }): Promise<FilterProxy>;
  };
  return proxy.startFilterProxy({
    ...options,
    isDomainAllowed: async (domain) => (await options.isDomainAllowed(domain)) && (await resolvesPublic(domain)),
  });
}

/** Destinations the filter proxy never reaches (0.18.38's own list, plus IPv4-mapped IPv6). */
const NON_PUBLIC = (() => {
  const list = new BlockList();
  for (const [network, prefix] of [
    ["0.0.0.0", 8], ["10.0.0.0", 8], ["100.64.0.0", 10], ["127.0.0.0", 8], ["169.254.0.0", 16], ["172.16.0.0", 12],
    ["192.0.0.0", 24], ["192.168.0.0", 16], ["198.18.0.0", 15], ["224.0.0.0", 4], ["240.0.0.0", 4],
  ] as const) list.addSubnet(network, prefix, "ipv4");
  for (const [network, prefix] of [["::", 128], ["::1", 128], ["fc00::", 7], ["fe80::", 10], ["ff00::", 8]] as const) list.addSubnet(network, prefix, "ipv6");
  return list;
})();

/** Whether `address` (an IP literal) is a public destination. */
export function isPublicAddress(address: string): boolean {
  const bare = address.replace(/^\[|\]$/g, "");
  const mapped = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/i.exec(bare)?.[1];
  const plain = mapped ?? bare;
  const family = isIP(plain);
  if (family === 4) return !NON_PUBLIC.check(plain, "ipv4");
  if (family === 6) return !NON_PUBLIC.check(plain, "ipv6");
  return false;
}

/** Whether `host` is a public IP literal, or a name all of whose addresses are public. */
async function resolvesPublic(host: string): Promise<boolean> {
  const bare = host.replace(/^\[|\]$/g, "");
  if (isIP(bare.replace(/^::ffff:/i, "")) || isIP(bare)) return isPublicAddress(bare);
  try {
    const addresses = await lookup(bare, { all: true, verbatim: true });
    return addresses.length > 0 && addresses.every(({ address }) => isPublicAddress(address));
  } catch {
    return false;
  }
}

function requireLandstrip(specifier: string): unknown {
  const bases: string[] = [];
  const packageDir = hostEnv().PI_PACKAGE_DIR ?? process.env.PI_PACKAGE_DIR;
  if (packageDir) {
    try {
      // The Runtime's `pi` is a symlink into npm/node_modules; resolve from its real location.
      bases.push(join(realpathSync(packageDir), "package.json"));
    } catch {
      // Fall through to the extension's own location.
    }
  }
  bases.push(import.meta.url);
  let lastError: unknown;
  for (const base of bases) {
    try {
      return createRequire(base)(specifier);
    } catch (error) {
      lastError = error;
    }
  }
  throw lastError instanceof Error ? lastError : new Error("@landstrip/landstrip is not installed");
}

/** Whether this host can sandbox at all; checked once per process. */
export function landstripStatus(): LandstripStatus {
  if (cachedStatus) return cachedStatus;
  if (process.env.CYPHER_PERMISSIONS_LANDSTRIP) {
    // Tests point at a specific binary.
    return (cachedStatus = doctor(process.env.CYPHER_PERMISSIONS_LANDSTRIP));
  }
  let binary: string;
  try {
    binary = landstripModule().binaryPath();
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    return (cachedStatus = { available: false, error: message, problem: sandboxProblem(message, readHostFacts()) });
  }
  return (cachedStatus = doctor(binary));
}

/** Runs `landstrip doctor`; a failure carries its `problem` as this host's facts explain it. */
export function doctor(binary: string, facts: () => HostFacts = readHostFacts): LandstripStatus {
  const failed = (status: LandstripStatus & { error: string }): LandstripStatus => ({ ...status, problem: sandboxProblem(status.error, facts(), status.binary) });
  if (!existsSync(binary)) return failed({ available: false, error: `Landstrip binary not found at ${binary}` });
  const result = spawnSync(binary, ["doctor"], { encoding: "utf8", timeout: 10_000 });
  const report = parseDoctorReport(`${result.stdout ?? ""}`);
  if (!report) return failed({ available: false, binary, error: `${result.stderr ?? ""}`.trim() || result.error?.message || "landstrip doctor failed" });
  if (result.status === 0 && report.ok) return { available: true, binary, implementation: report.implementation };
  return failed({ available: false, binary, ...(report.implementation ? { implementation: report.implementation } : {}), error: report.message ?? (`${result.stderr ?? ""}`.trim() || "landstrip doctor failed") });
}

export interface DoctorReport {
  ok: boolean;
  implementation?: string;
  message?: string;
}

/**
 * `landstrip doctor`'s last stdout line, in either shape it has had: up to 0.18.x a flat
 * `{"ok":true,"platform":"macos","implementation":"seatbelt"}`; since 0.20 a Varlink reply,
 * `{"parameters":{"ok":true,"platform":"macos",...}}` ended by a NUL byte, with `error` (top level or in `parameters`) naming a failure and no
 * `implementation`, which then comes from the platform (Seatbelt on macOS, Landlock on Linux,
 * AppContainer on Windows; landstrip(1) "Platform limits"). The engine reads the same report
 * (crates/engine/src/pi/permissions.rs `doctor`). Undefined when the line is not a JSON object.
 */
export function parseDoctorReport(stdout: string): DoctorReport | undefined {
  let parsed: unknown;
  try {
    // A Varlink reply ends with a NUL byte.
    parsed = JSON.parse(stdout.replaceAll("\0", "\n").trim().split("\n").pop() ?? "");
  } catch {
    return undefined;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return undefined;
  const top = parsed as Record<string, unknown>;
  const inner = top.parameters && typeof top.parameters === "object" && !Array.isArray(top.parameters) ? (top.parameters as Record<string, unknown>) : {};
  const text = (value: unknown) => (typeof value === "string" && value.trim() ? value.trim() : undefined);
  // 0.23 puts a failed probe's text in `parameters.error` (verbatim on ubuntu-24.04, landstrip-doctor-v1.json).
  const failed = text(top.error) ?? text(inner.error);
  const ok = !failed && (top.ok === true || inner.ok === true);
  const platform = text(top.platform) ?? text(inner.platform);
  const implementation =
    text(top.implementation) ??
    text(inner.implementation) ??
    (platform === "macos" ? "seatbelt" : platform === "linux" ? "landlock" : platform === "windows" ? "appcontainer" : undefined);
  const message = text(top.message) ?? text(inner.message) ?? text(inner.context) ?? failed;
  return { ok, ...(implementation ? { implementation } : {}), ...(message ? { message } : {}) };
}

/** For tests. */
export function resetLandstripStatus(): void {
  cachedStatus = undefined;
}

export interface LandstripPolicy {
  filesystem: {
    allowRead: string[];
    denyRead: string[];
    allowWrite: string[];
    denyWrite: string[];
  };
  network: {
    allowNetwork: boolean;
    allowLocalBinding: boolean;
    allowAllUnixSockets: boolean;
    allowUnixSockets: string[];
    /** The filter proxy's local port (filtered network mode). */
    httpProxyPort?: number;
  };
}

export interface ConcretePaths {
  /** Existing sensitive files and directories: denied for reads. */
  sensitiveRead: string[];
  /** Sensitive paths for write rules, including ones that do not exist yet. */
  sensitiveWrite: string[];
  protectedPaths: string[];
  /** Roots of Cypher's own data; `splitSelf` carves the exception patterns out. */
  selfRoots: string[];
  selfExceptions: string[];
}

export interface CompileInput {
  config: PermissionsConfig;
  level: LevelName;
  roots: readonly string[];
  supportDirs: readonly string[];
  tempDirs: readonly string[];
  paths: ConcretePaths;
  /** Path grants that apply to this launch (see GrantStore.forSandbox): never sensitive. */
  grants: readonly Grant[];
  /** ripgrep for `grep`: reads only, no network. */
  readOnly?: boolean;
  /** Filtered network mode: the command reaches the network only through this proxy port. */
  proxyPort?: number;
  home?: string;
  /** A linked worktree's git directories outside it (core.ts `gitWritable`). */
  gitWritable?: string[];
}

export interface CompiledPolicy {
  policy: LandstripPolicy;
}

/**
 * Devices every command may write. macOS needs `/dev/stdout` and friends
 * listed; Linux reaches them through the process's own descriptors, and
 * Landlock rejects a rule on what they resolve to (a pipe).
 */
export const DEVICES: readonly string[] =
  process.platform === "darwin"
    ? ["/dev/null", "/dev/tty", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/stdout", "/dev/stderr", "/dev/fd", "/dev/dtracehelper"]
    : ["/dev/null", "/dev/tty", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/full"];

/** A single-entry glob for `path`. Landstrip 0.23 reads it as a denied subtree (write roots beneath carved out), so the policy no longer emits these as anchors (see `foldedRoot` in compilePolicy). */
export function entryPattern(path: string): string {
  const escaped = [...path].map((char) => (char === "*" || char === "?" || char === "[" ? `[${char}]` : char === "]" ? "?" : char));
  // Find the last plain character and make it a one-character class.
  for (let index = escaped.length - 1; index >= 0; index--) {
    const char = escaped[index];
    if (char.length === 1 && char !== "/" && char !== "?" && char !== "\\") {
      escaped[index] = `[${char}]`;
      return escaped.join("");
    }
    if (char.length > 1 || char === "?") return escaped.join("");
  }
  return escaped.join("");
}

/** Whether `path`'s components match the leading components of `pattern`. */
function prefixMatches(path: string, pattern: string): boolean {
  const have = path.split("/").filter(Boolean);
  const want = pattern.split("/").filter(Boolean);
  for (let index = 0; index < have.length; index++) {
    const part = want[index];
    if (part === undefined) return false;
    if (part === "**") return true;
    if (!globToRegExp(part).test(have[index])) return false;
  }
  return true;
}

/**
 * Deny roots for Cypher's own data inside a writable root, without covering
 * the excepted subtrees (`worktrees/`): a self root with an exception beneath
 * it is split into its children, down to six levels (a workspace bot's
 * folder lies five below the data directory: `orgs/<org>/<user>/bots/<id>`).
 */
export function splitSelf(selfRoot: string, exceptions: readonly string[], depth = 0): string[] {
  if (exceptions.some((exception) => globToRegExp(exception).test(selfRoot))) return [];
  const holdsException = exceptions.some(
    (exception) => prefixMatches(selfRoot, exception) && exception.split("/").filter(Boolean).length > selfRoot.split("/").filter(Boolean).length,
  );
  if (!holdsException || depth >= 6) return [selfRoot];
  let names: string[];
  try {
    names = readdirSync(selfRoot);
  } catch {
    return [selfRoot];
  }
  return names.flatMap((name) => {
    const child = join(selfRoot, name);
    let isDir = false;
    try {
      isDir = statSync(child).isDirectory();
    } catch {
      return [child];
    }
    if (exceptions.some((exception) => globToRegExp(exception).test(child))) return [];
    return isDir ? splitSelf(child, exceptions, depth + 1) : [child];
  });
}

function unique(paths: Iterable<string>): string[] {
  return [...new Set(paths)].sort();
}

export function compilePolicy(input: CompileInput): CompiledPolicy {
  const { config, level, grants, paths } = input;
  const home = input.home ?? homedir();
  const matrix = config.levels[level];

  // Grants on domains, tools and commands are not filesystem rules.
  const fileGrants = grants
    .map((grant) => ({ ...grant, paths: grant.paths.filter((path) => path.startsWith("/")) }))
    .filter((grant) => grant.paths.length > 0);
  const readCovered = (path: string) => fileGrants.some((grant) => grantCovers(grant, "read", path));
  const writeCovered = (path: string) => fileGrants.some((grant) => grantCovers(grant, "write", path));

  const allowWrite = new Set<string>(input.readOnly ? ["/dev/null"] : [...DEVICES, ...input.tempDirs]);
  if (!input.readOnly) {
    if (matrix.workspace.write === "allow") {
      for (const root of input.roots) allowWrite.add(root);
      for (const dir of input.supportDirs) allowWrite.add(dir);
      for (const dir of input.gitWritable ?? []) allowWrite.add(dir);
    }
    if (matrix.external.write === "allow") allowWrite.add("/");
    for (const grant of fileGrants) {
      if (grant.capability === "write") for (const path of grant.paths) allowWrite.add(path);
    }
  }
  const writeRoots = [...allowWrite].filter((path) => !path.startsWith("/dev/"));
  const insideWritable = (path: string) => writeRoots.some((root) => isUnder(path, root));

  const denyWrite = new Set<string>();
  const denyRead = new Set<string>();

  if (matrix.sensitive.read !== "allow") {
    for (const path of paths.sensitiveRead) {
      if (readCovered(path)) continue;
      denyRead.add(path);
      if (insideWritable(path)) {
        denyWrite.add(path);
      }
    }
  }
  if (!input.readOnly) {
    const guarded: string[] = [];
    if (matrix.sensitive.write !== "allow") guarded.push(...paths.sensitiveWrite);
    if (level !== "full-access") {
      guarded.push(...paths.protectedPaths);
      for (const selfRoot of paths.selfRoots) {
        for (const root of writeRoots) {
          if (isUnder(selfRoot, root)) guarded.push(...splitSelf(selfRoot, paths.selfExceptions));
        }
      }
    }
    for (const path of guarded) {
      if (writeCovered(path) || !insideWritable(path)) continue;
      denyWrite.add(path);
    }
    // A project inside a root every command writes (a checkout under /tmp: temp dirs stay
    // writable) is only as writable as the level says: where the workspace is not writable (the
    // read-only level, a read-only subagent's cap) its roots are denied beneath that root.
    if (matrix.workspace.write !== "allow") {
      for (const root of input.roots) {
        if (writeCovered(root) || !insideWritable(root)) continue;
        denyWrite.add(root);
      }
    }
  }

  // Renaming an ancestor would move a denied path out from under its rule. Landstrip (0.23+) refuses
  // that itself: it anchors every ancestor of a write denial up to the write root, except a write
  // root's own entry, which it carves out with the root. So a write root inside another (a project
  // under a temp dir) is folded into the outer one: listed apart, the project could be renamed away
  // with its secret. It stays listed only where a denial covers it (the chat's own folder in a denied
  // data dir): there the carve-out is what makes it writable. Cypher used to add its own anchor
  // patterns on those ancestors; Landstrip 0.23 reads a pattern as a denied subtree, so they refused
  // every file beside a nested project that the policy's write check calls writable (audit A1:
  // `date > <tmp>/outside/x` refused in the sandbox, then promoted outside as an inspection).
  // Proven against Landstrip 0.23.1: cypher-permissions.staged.test.mjs, "nested write roots".
  const foldedRoot = (path: string) =>
    !path.startsWith("/dev/") &&
    writeRoots.some((root) => root !== path && isUnder(path, root)) &&
    ![...denyWrite].some((denied) => isUnder(path, denied));

  let allowRead = ["/"];
  if (matrix.external.read !== "allow") {
    // Only the workspace, the toolchain and the system stay readable.
    allowRead = unique([...input.roots, ...input.supportDirs, ...input.tempDirs, ...fileGrants.flatMap((grant) => grant.paths)]);
    denyRead.add(dirname(home));
  }

  // No secret is readable here (a command that needs one runs outside the
  // sandbox), so the network is open, or only through the filter proxy.
  const filtered = config.network.mode === "filtered";
  const allowNetwork = !input.readOnly && !filtered;
  const viaProxy = !input.readOnly && filtered && input.proxyPort !== undefined;

  return {
    policy: {
      filesystem: {
        allowRead,
        denyRead: unique(denyRead),
        allowWrite: unique([...allowWrite].filter((path) => !foldedRoot(path))),
        denyWrite: unique(denyWrite),
      },
      network: {
        allowNetwork,
        allowLocalBinding: !input.readOnly && config.network.localBinding,
        allowAllUnixSockets: false,
        allowUnixSockets: unique([...(allowNetwork ? NAME_RESOLUTION_SOCKETS : []), ...config.network.unixSockets.map((socket) => expandHome(socket, home))]).filter(isSocket),
        ...(viaProxy ? { httpProxyPort: input.proxyPort } : {}),
      },
    },
  };
}

/**
 * The sockets a program resolves host names through, per platform. On macOS every lookup
 * (getaddrinfo, curl, git, npm) asks mDNSResponder over this Unix socket: a sandbox that keeps the
 * network but refuses the socket fails every name with "Could not resolve host" while connects by
 * address work (audit A2, proven with Landstrip 0.23.1, which has no DNS allowance of its own). So
 * the socket goes with the network: allowed exactly when `allowNetwork` is. Filtered mode leaves it
 * out: the filter proxy resolves names itself, and a lookup the proxy never sees is a channel past it.
 * Linux resolves over UDP (resolv.conf), which `allowNetwork` already covers.
 */
export const NAME_RESOLUTION_SOCKETS: readonly string[] = process.platform === "darwin" ? ["/private/var/run/mDNSResponder"] : [];

function isSocket(path: string): boolean {
  try {
    return statSync(path).isSocket();
  } catch {
    return false;
  }
}

/** Remove secret-looking variables unless a grant lets one through. */
export function scrubEnv(env: NodeJS.ProcessEnv, patterns: readonly string[], allowed: readonly string[] = []): NodeJS.ProcessEnv {
  const matchers = patterns.map((pattern) => globToRegExp(pattern, false));
  const keep = new Set(allowed);
  const out: NodeJS.ProcessEnv = {};
  for (const [name, value] of Object.entries(env)) {
    if (!keep.has(name) && matchers.some((matcher) => matcher.test(name))) continue;
    out[name] = value;
  }
  return out;
}

export function shellQuote(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

export interface PolicyFile {
  path: string;
  dispose(): void;
}

export function writePolicyFile(policy: LandstripPolicy): PolicyFile {
  const dir = mkdtempSync(join(tmpdir(), "cypher-permissions-"));
  const path = join(dir, "policy.json");
  writeFileSync(path, JSON.stringify(policy), { mode: 0o600 });
  return {
    path,
    dispose() {
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

/** The shell line Pi runs instead of the agent's command. */
export function wrapCommand(binary: string, policyPath: string, shell: string, command: string): string {
  return `exec ${shellQuote(binary)} run -p ${shellQuote(policyPath)} -- ${shellQuote(shell)} -c ${shellQuote(command)}`;
}

/** Temp directories every command may write. */
export function tempDirs(): string[] {
  const out = new Set<string>();
  for (const candidate of [tmpdir(), process.env.TMPDIR, "/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"]) {
    if (!candidate) continue;
    try {
      out.add(realpathSync(candidate));
    } catch {
      // Missing on this platform.
    }
  }
  return [...out];
}

/** Landstrip's denial events (Linux) as `operation path` pairs, for the agent's hint. */
export interface DenialEvent {
  kind: "filesystem" | "network";
  operation: string;
  target: string;
}

export function parseDenials(output: string): { denials: DenialEvent[]; rest: string } {
  const denials: DenialEvent[] = [];
  const kept: string[] = [];
  for (const line of output.split("\n")) {
    const trimmed = line.trim();
    if (trimmed.startsWith("{\"kind\":")) {
      try {
        const event = JSON.parse(trimmed) as { kind?: string; operation?: string; path?: string; target?: string; code?: string };
        if (event.kind === "filesystem" && event.path) {
          denials.push({ kind: "filesystem", operation: event.operation ?? "access", target: event.path });
          continue;
        }
        if (event.kind === "network" && event.target) {
          denials.push({ kind: "network", operation: event.operation ?? "connect", target: event.target });
          continue;
        }
      } catch {
        // Not an event; keep the line.
      }
    }
    kept.push(line);
  }
  return { denials, rest: kept.join("\n") };
}

/**
 * Output that looks like the sandbox's doing even when it reported nothing:
 * a refused syscall, or a credential it hides failing like a wrong one.
 */
export const DENIAL_TEXT =
  /Operation not permitted|Permission denied|EPERM|EACCES|Could not resolve host|Couldn't resolve host|getaddrinfo|ENOTFOUND|Network is unreachable|Host key verification failed|Authentication failed|could not read Username|terminal prompts disabled|Unable to locate credentials|not logged in|SecKeychain|keychain/i;
