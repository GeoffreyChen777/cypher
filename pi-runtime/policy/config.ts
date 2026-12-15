/**
 * Configuration: built-in defaults, the user's `permissions.json` in the Pi
 * agent directory, and a project's `.pi/permissions.json`, which may only make
 * things stricter (the agent can write the project, and the project itself may
 * be hostile).
 */

import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { isCommandRule, patternError } from "./commands.ts";
import type { CommandRule } from "./commands.ts";

export type Decision = "allow" | "elevate" | "deny";
export type ApprovalMode = "deny" | "ask" | "assisted";
export type Zone = "workspace" | "external" | "sensitive";
export type Capability = "read" | "write";
export type LevelName = "read-only" | "standard" | "full-access";

export interface CellDecisions {
  read: Decision;
  write: Decision;
}

export type LevelMatrix = Record<Zone, CellDecisions>;

/** A persistent ("always") grant, written by a human approval. */
export interface Rule {
  capability: "read" | "write";
  path: string;
  createdAt: string;
  /** The project it applies in (`projectIdentity`); every project when absent. */
  project?: string;
}

export interface PermissionsConfig {
  version: 1;
  defaultLevel: LevelName;
  levels: Record<LevelName, LevelMatrix>;
  /** Keyed `<zone>.<capability>`, `protected.write`, `network`, `tools`, `escalate`. */
  approval: Record<string, ApprovalMode>;
  /** The run's subagent access (`ACCESS_CAPS`), applied by `capAccess`; never read from a file. */
  access?: AccessName;
  judge: { model: string | null; timeoutMs: number };
  ask: { timeoutMs: number | null };
  sensitive: string[];
  protected: string[];
  self: string[];
  /** The permission system's own files: a change there always asks the user. */
  permissionSystem: string[];
  writableSupport: string[];
  envScrub: string[];
  network: {
    localBinding: boolean;
    unixSockets: string[];
    /**
     * `open`: commands reach the network directly. `filtered`: only through a
     * proxy that lets the allowed domains through and asks for the rest.
     */
    mode: "open" | "filtered";
    allowDomains: string[];
  };
  tools: { mcp: Decision; overrides: Record<string, Decision> };
  /**
   * Names that make a command dangerous wherever they appear: kube contexts,
   * cloud profiles and projects, ssh hosts, branches, database hosts
   * (globs, case-insensitive; risk.ts).
   */
  protectedTargets: string[];
  /** The user's own inspection entries: patterns that run outside the sandbox without asking (risk.ts R0). */
  inspect: string[][];
  rules: Rule[];
  /**
   * Commands that run outside the sandbox (`allow`), ask first (`ask`) or
   * never run (`deny`); see commands.ts. The strictest match wins.
   */
  commands: CommandRule[];
}

export const CONFIG_FILE = "permissions.json";
export const PROJECT_CONFIG_FILE = join(".pi", "permissions.json");

/**
 * Pattern syntax: `~/` is the home directory, `<root>/` each workspace root,
 * a leading `**` plus `/` matches anywhere, a leading `!` makes an exception.
 */
export const DEFAULT_SENSITIVE: readonly string[] = [
  // Credentials in the home directory. In ~/.ssh the config, the known hosts
  // and the public keys are not secret.
  "~/.ssh/**",
  "!~/.ssh/config",
  "!~/.ssh/known_hosts",
  "!~/.ssh/known_hosts.old",
  "!~/.ssh/*.pub",
  "~/.gnupg/**",
  "~/.aws/**",
  "~/.azure/**",
  "~/.config/gcloud/**",
  "~/.kube/**",
  "~/.docker/config.json",
  "~/.netrc",
  "~/.npmrc",
  "~/.pypirc",
  "~/.config/gh/**",
  "~/.git-credentials",
  "~/.config/git/credentials",
  // Iteration 3 (names; what a file holds is read too: defaults.ts `secretByContent`).
  "~/.config/sops/age/keys.txt",
  "~/.android/adbkey",
  "~/.gem/credentials",
  "~/.m2/settings.xml",
  "~/.m2/settings-security.xml",
  "~/.config/glab-cli/config.yml",
  "~/.config/configstore/*.json",
  "~/.ngrok2/ngrok.yml",
  "~/.config/ngrok/ngrok.yml",
  // Iteration 2: tools' own credential stores (a token or password file, by the tool that writes it).
  "~/.cargo/credentials",
  "~/.cargo/credentials.toml",
  "~/.vault-token",
  "~/.config/hub",
  "~/.terraform.d/credentials.tfrc.json",
  "~/.pgpass",
  "~/.my.cnf",
  "~/.s3cfg",
  "~/.config/rclone/rclone.conf",
  "~/.cache/huggingface/token",
  "~/.huggingface/token",
  "~/.claude/.credentials.json",
  "~/.codex/auth.json",
  "~/.config/op/**",
  "~/.password-store/**",
  "~/.local/share/keyrings/**",
  "~/Library/Keychains/**",
  "~/Library/Cookies/**",
  "~/Library/Application Support/Google/Chrome/**",
  "~/Library/Application Support/BraveSoftware/**",
  "~/Library/Application Support/Microsoft Edge/**",
  "~/Library/Application Support/Arc/**",
  "~/Library/Application Support/Firefox/**",
  "~/Library/Safari/**",
  "~/.mozilla/**",
  "~/.config/google-chrome/**",
  "~/.config/chromium/**",
  // A process's environment, as a file (Linux).
  "/proc/*/environ",
  "/proc/self/environ",
  // Secrets in any project.
  "**/.env",
  "**/.env.*",
  "!**/.env.example",
  "!**/.env.sample",
  "!**/.env.template",
  "**/*.pem",
  "**/*.key",
  "**/id_rsa*",
  "**/id_ed25519*",
  "**/id_ecdsa*",
  "**/*.p12",
  "**/*.pfx",
  "**/*.keystore",
  "**/*.jks",
  // Iteration 2: project files that hold secrets by their tool's convention (direnv, Cloudflare's local vars, a cloud
  // service account's key). Not `*.tfvars`, which as often holds plain settings: the judge's.
  "**/.envrc",
  // A file named for its environment (`prod.env`, `secrets.env`); App Store Connect keys. (A project's `.npmrc` is
  // as often plain registry settings that npm reads in the sandbox: a token in it is found by its content.)
  "**/*.env",
  "!**/*.example.env",
  "!**/*.sample.env",
  "**/*.p8",
  "**/.dev.vars",
  "**/service-account*.json",
  "**/*-service-account.json",
  // Cypher's and Pi's own credentials and other chats' transcripts. Not the
  // files the user attached to a chat (`uploads/`): they are there to be read.
  "~/.cypher*/session.json",
  "~/.cypher*/*/session.json",
  "~/.cypher*/github-account.json",
  "~/.cypher*/*/github-account.json",
  "~/.cypher*/profiles/**",
  "~/.cypher*/*/profiles/**",
  "~/.cypher*/orgs/**",
  "~/.cypher*/*/orgs/**",
  "!~/.cypher*/orgs/*/*/uploads/**",
  "!~/.cypher*/*/orgs/*/*/uploads/**",
  "!~/.cypher*/profiles/*/uploads/**",
  "!~/.cypher*/*/profiles/*/uploads/**",
  "~/.cypher*/pi-runtime/agent/auth.json",
  "~/.cypher*/*/pi-runtime/agent/auth.json",
  "~/.cypher*/pi-runtime/agent/mcp-auth.json",
  "~/.cypher*/*/pi-runtime/agent/mcp-auth.json",
  "~/.cypher*/pi-runtime/agent/sessions/**",
  "~/.cypher*/*/pi-runtime/agent/sessions/**",
  "~/.pi/agent/auth.json",
  "~/.pi/agent/sessions/**",
];

/** Readable, but a write runs code outside the sandbox later. */
export const DEFAULT_PROTECTED: readonly string[] = [
  "**/.git/config",
  "**/.git/config.worktree",
  "**/.git/hooks/**",
  "**/.git/modules/**/config",
  "**/.git/modules/**/hooks/**",
  // Another Cypher instance's policy, settings, extensions and Runtime: a
  // write there runs code in that instance later. The running one is `self`.
  "~/.cypher*/pi-runtime/agent/permissions.json",
  "~/.cypher*/*/pi-runtime/agent/permissions.json",
  "~/.cypher*/pi-runtime/agent/settings.json",
  "~/.cypher*/*/pi-runtime/agent/settings.json",
  "~/.cypher*/pi-runtime/agent/extensions/**",
  "~/.cypher*/*/pi-runtime/agent/extensions/**",
  // Its reviewing model's provider, its audit log and its sessions (the running instance's and the
  // installed app's are the permission system itself, `DEFAULT_PERMISSION_SYSTEM`).
  "~/.cypher*/pi-runtime/agent/models.json",
  "~/.cypher*/*/pi-runtime/agent/models.json",
  "~/.cypher*/pi-runtime/agent/permission-audit.jsonl",
  "~/.cypher*/*/pi-runtime/agent/permission-audit.jsonl",
  "~/.cypher*/pi-runtime/agent/sessions/**",
  "~/.cypher*/*/pi-runtime/agent/sessions/**",
  "~/.cypher*/pi-runtime/versions/**",
  "~/.cypher*/*/pi-runtime/versions/**",
  // The permission system's own state: what each chat made (ledger.ts), the judge's health.
  "~/.cypher*/pi-runtime/agent/cypher-permissions/**",
  "~/.cypher*/*/pi-runtime/agent/cypher-permissions/**",
  "~/.pi/agent/cypher-permissions/**",
  // A project's own rules can only tighten (deny or ask): removing one loosens them.
  "<root>/.pi/permissions.json",
  // A project's Pi settings and the code Pi loads from it (extensions, packages).
  "<root>/.pi/settings.json",
  "<root>/.pi/extensions/**",
  "<root>/.pi/npm/**",
  "<root>/.pi/git/**",
  "<root>/.gitmodules",
  "<root>/.envrc",
  "<root>/.vscode/tasks.json",
  "<root>/.husky/**",
  "~/.ssh/config",
  "~/.gitconfig",
  "~/.config/git/**",
  "~/.zshrc",
  "~/.zprofile",
  "~/.zshenv",
  "~/.zlogin",
  "~/.bashrc",
  "~/.bash_profile",
  "~/.bash_login",
  "~/.profile",
  "~/.config/fish/**",
  "~/Library/LaunchAgents/**",
  "~/.config/systemd/user/**",
  "~/.config/autostart/**",
];

/**
 * The permission system itself: the policy files, the settings that say
 * which extensions load, the extension's own code, the audit log and its
 * health file, and the session files an approval is restored from. Changing
 * any of them changes what permission control does next, so a change here
 * always asks the user: no rule, grant or reviewing model ever approves one
 * (core.ts `alwaysAsk`, the always-ask floor).
 *
 * Reading them is ordinary work (a diagnosis reads the audit log).
 */
/**
 * This extension's own files, where this process loaded them from: the library
 * (`…/policy/**`), the checked tools it enforces through (`…/tools/**`, the shared tool
 * module), the Pi extension beside it (`…/extensions/cypher-permissions.ts`) and the
 * library's old place (`…/extensions/cypher-permissions/**`, which a Runtime still carries).
 */
const SELF_EXTENSION: readonly string[] = (() => {
  try {
    const here = dirname(fileURLToPath(import.meta.url));
    let real = here;
    try {
      real = realpathSync.native(here);
    } catch {}
    const root = dirname(real);
    return [`${real}/**`, `${root}/tools/**`, `${root}/extensions/cypher-permissions.ts`, `${root}/extensions/cypher-permissions/**`];
  } catch {
    return [];
  }
})();

export const DEFAULT_PERMISSION_SYSTEM: readonly string[] = [
  // Iteration 2: the installed Runtime's copy of the permission extension (the Runtime itself is the installed app's).
  "~/.cypher/pi-runtime/current/**/extensions/cypher-permissions.ts",
  "~/.cypher/pi-runtime/current/**/extensions/cypher-permissions/**",
  "~/.cypher/pi-runtime/versions/*/**/extensions/cypher-permissions.ts",
  "~/.cypher/pi-runtime/versions/*/**/extensions/cypher-permissions/**",
  // The permission library's place since the runtime redesign (`<runtime>/policy/`).
  "~/.cypher/pi-runtime/current/policy/**",
  "~/.cypher/pi-runtime/versions/*/policy/**",
  // The checked tools the library enforces through (the shared tool module, `<runtime>/tools/`).
  "~/.cypher/pi-runtime/current/tools/**",
  "~/.cypher/pi-runtime/versions/*/tools/**",
  // The installed app's policy, settings, extensions, audit and sessions, and its reviewing model's
  // provider (a base URL the agent set could always approve). The running instance's own agent
  // directory is added by `permissionSystemPatterns`. Another instance's (a development copy a task
  // starts and tests) is `DEFAULT_PROTECTED`: guarded, for the reviewing model, not the owner-only
  // floor (fixes 2026-12, item 2).
  "~/.cypher/pi-runtime/agent/permissions.json",
  "~/.cypher/pi-runtime/agent/settings.json",
  "~/.cypher/pi-runtime/agent/extensions/**",
  "~/.cypher/pi-runtime/agent/sessions/**",
  "~/.cypher/pi-runtime/agent/permission-audit.jsonl",
  "~/.cypher/pi-runtime/agent/cypher-permissions/**",
  "~/.cypher/pi-runtime/agent/models.json",
  "~/.pi/agent/permissions.json",
  "~/.pi/agent/settings.json",
  "~/.pi/agent/models.json",
  "~/.pi/agent/extensions/**",
  "~/.pi/agent/sessions/**",
  "~/.pi/agent/permission-audit.jsonl",
  "~/.pi/agent/cypher-permissions/**",
  // The extension's code in the installed Runtime (another instance's Runtime is `DEFAULT_PROTECTED`).
  "~/.cypher/pi-runtime/versions/*/extensions/cypher-permissions*",
  "~/.cypher/pi-runtime/versions/*/extensions/cypher-permissions/**",
  // A project's own rules, settings and the code Pi loads from it, in any checkout (Pi reads
  // `<cwd>/.pi/settings.json` and loads `<cwd>/.pi/extensions/` and the packages it installs under
  // `.pi/npm`, `.pi/git` in a trusted project).
  "**/.pi/permissions.json",
  "**/.pi/settings.json",
  "**/.pi/extensions/**",
  "**/.pi/npm/**",
  "**/.pi/git/**",
];

/** The permission-system list for the instance whose agent directory this is. */
export function permissionSystemPatterns(agentDir: string | undefined): string[] {
  if (!agentDir) return [...DEFAULT_PERMISSION_SYSTEM];
  let dir = agentDir;
  try {
    dir = realpathSync.native(agentDir);
  } catch {
    // A missing directory stays as given.
  }
  return [
    ...new Set([
      `${dir}/${CONFIG_FILE}`,
      `${dir}/settings.json`,
      `${dir}/models.json`,
      `${dir}/extensions/**`,
      `${dir}/sessions/**`,
      `${dir}/permission-audit.jsonl`,
      `${dir}/cypher-permissions/**`,
      // Iteration 2: the extension that enforces it, as this process loaded it (wherever the Runtime is).
      ...SELF_EXTENSION,
      ...DEFAULT_PERMISSION_SYSTEM,
    ]),
  ];
}

/**
 * Cypher's and Pi's own data: policy, settings, extensions and the Runtime.
 * Readable (the shell runs the Runtime's binaries), but only a human may
 * approve a write: the judge must not approve edits to its own policy.
 *
 * Only the instance that is running (`selfPatterns`) and the installed app
 * are guarded: another instance's data (a development copy the agent starts
 * and tests) is ordinary external data. Its secrets stay sensitive through
 * the `~/.cypher*` patterns above.
 */
export const DEFAULT_SELF: readonly string[] = [
  "~/.cypher/**",
  "!~/.cypher/worktrees/**",
  "~/.pi/**",
];

/**
 * The running instance's own data root: the Pi agent directory is
 * `<root>/pi-runtime/agent` in a Cypher data directory, and is itself the
 * root anywhere else.
 */
export function instanceRoot(agentDir: string): string {
  const parent = dirname(agentDir);
  const root = basename(agentDir) === "agent" && basename(parent) === "pi-runtime" ? dirname(parent) : agentDir;
  try {
    return realpathSync.native(root);
  } catch {
    return root;
  }
}

/**
 * The chat's project folders that Cypher itself made inside its data: a
 * workspace bot's folder, `<data>/orgs/<org>/<user>/bots/<id>` (or
 * `<data>/profiles/<name>/bots/<id>` without an account), where the engine
 * runs that workspace's chats. For the chat working in one it is its project
 * like any other, not other chats' data and not Cypher's own (paths.ts).
 * Only a folder of that shape in the running instance's data counts: a chat
 * opened on `~/.ssh` or on the data directory itself earns nothing.
 */
export function ownFolders(roots: readonly string[], agentDir: string): string[] {
  const data = instanceRoot(agentDir);
  return roots.filter((root) => {
    const parts = relative(data, root).split(sep);
    if (parts.some((part) => part === "" || part === "..")) return false;
    return (parts.length === 5 && parts[0] === "orgs" && parts[3] === "bots") || (parts.length === 4 && parts[0] === "profiles" && parts[2] === "bots");
  });
}

/** The self list for the instance whose agent directory this is. */
export function selfPatterns(agentDir: string | undefined): string[] {
  if (!agentDir) return [...DEFAULT_SELF];
  const root = instanceRoot(agentDir);
  return [...new Set([`${root}/**`, `!${root}/worktrees/**`, ...DEFAULT_SELF])];
}

export const DEFAULT_WRITABLE_SUPPORT: readonly string[] = [
  "~/.npm/**",
  "~/.cache/**",
  "~/Library/Caches/**",
  "~/.cargo/registry/**",
  "~/.cargo/git/**",
  "~/go/pkg/mod/**",
  "~/.gradle/caches/**",
  "~/.pnpm-store/**",
  "~/.bun/install/cache/**",
  "~/.yarn/berry/cache/**",
  // Toolchains and SDKs: what builds download and generate outside the
  // project. Not the places that hold programs run later from PATH or at
  // login (~/.cargo/bin, ~/.local/bin, ~/go/bin, a global npm prefix):
  // installing there is dangerous (risk.ts).
  "~/.rustup/toolchains/**",
  "~/.rustup/downloads/**",
  "~/.rustup/tmp/**",
  "~/.m2/repository/**",
  "~/.gradle/wrapper/**",
  "~/.gradle/daemon/**",
  "~/.gradle/native/**",
  "~/.nuget/packages/**",
  "~/.local/share/pnpm/store/**",
  "~/.deno/**",
  "~/.pub-cache/**",
  "~/.cocoapods/repos/**",
  "~/Library/Developer/Xcode/DerivedData/**",
  "~/Library/Developer/CoreSimulator/Caches/**",
  "~/.android/avd/**",
  "~/.android/cache/**",
  "~/.expo/**",
  "~/.virtualenvs/**",
  "~/.local/share/virtualenvs/**",
  "~/.local/share/uv/**",
  "~/.pyenv/versions/**",
  // ssh records a new host here.
  "~/.ssh/known_hosts",
];

/** Domains a filtered network allows without asking (`*.x` covers subdomains). */
export const DEFAULT_ALLOW_DOMAINS: readonly string[] = [
  "github.com",
  "*.github.com",
  "*.githubusercontent.com",
  "registry.npmjs.org",
  "*.npmjs.org",
  "registry.yarnpkg.com",
  "pypi.org",
  "files.pythonhosted.org",
  "crates.io",
  "*.crates.io",
  "static.rust-lang.org",
  "proxy.golang.org",
  "sum.golang.org",
  "repo.maven.apache.org",
  "repo1.maven.org",
  "rubygems.org",
  "*.rubygems.org",
  "registry-1.docker.io",
];

/** Target names that are production unless the user says otherwise. */
export const DEFAULT_PROTECTED_TARGETS: readonly string[] = [
  "prod", "production", "prd",
  "prod-*", "prod_*", "prod.*",
  "*-prod", "*_prod", "*.prod",
  "*-prod-*", "*_prod_*", "*.prod.*",
  "*-production", "*.production",
];

export const DEFAULT_ENV_SCRUB: readonly string[] = [
  "*_TOKEN",
  "*_SECRET",
  "*_SECRET_KEY",
  "*_API_KEY",
  "*_APIKEY",
  "*_PASSWORD",
  "*_ACCESS_KEY",
  "*_PRIVATE_KEY",
  "AWS_*",
  "GH_TOKEN",
  "GITHUB_TOKEN",
  "SSH_AUTH_SOCK",
  "CYPHER_ENGINE_SOCKET",
];

const STANDARD: LevelMatrix = {
  workspace: { read: "allow", write: "allow" },
  external: { read: "allow", write: "elevate" },
  sensitive: { read: "elevate", write: "elevate" },
};

/**
 * A subagent profile's access (owner decision 2026-12-12): what a run of a read-only profile
 * (`readonly: true`; the engine passes `CYPHER_SUBAGENT_ACCESS`) may do, on top of whatever level
 * its chat runs at, on every runtime. Each row tightens the levels' matrices (never loosens), caps
 * the level, and sets approval modes. `read-only`: bash and reads as the level allows, no write
 * anywhere (project, outside, sensitive) except scratch space (temp dirs: the sandbox keeps them
 * writable), never outside the sandbox (an escalation is refused, a command rule does not take a
 * command out of it), and no level above standard (full access would skip the sandbox).
 */
export type AccessName = "read-only";
export const ACCESS_ENV = "CYPHER_SUBAGENT_ACCESS";
export const ACCESS_CAPS: Record<AccessName, { matrix: Partial<Record<Zone, Partial<Record<Capability, Decision>>>>; maxLevel: LevelName; approval: Record<string, ApprovalMode>; scratchWrite: boolean; outsideByRule: boolean; reason: string }> = {
  "read-only": {
    matrix: { workspace: { write: "deny" }, external: { write: "deny" }, sensitive: { write: "deny" } },
    maxLevel: "standard",
    approval: { escalate: "deny" },
    scratchWrite: true,
    outsideByRule: false,
    reason: "this is a read-only subagent: it may read and run commands in the sandbox, but write only in temp dirs",
  },
};

/** The access a run was started with (`CYPHER_SUBAGENT_ACCESS`); undefined for any other value. */
export function accessName(value: string | undefined): AccessName | undefined {
  return value !== undefined && Object.hasOwn(ACCESS_CAPS, value) ? (value as AccessName) : undefined;
}

/** The configuration with an access row applied: every level's matrix tightened, the approval modes set. */
export function capAccess(config: PermissionsConfig, access: AccessName | undefined): PermissionsConfig {
  if (!access) return config;
  const cap = ACCESS_CAPS[access];
  const levels = structuredClone(config.levels);
  for (const level of Object.keys(levels) as LevelName[]) {
    for (const [zone, row] of Object.entries(cap.matrix) as [Zone, Partial<Record<Capability, Decision>>][]) {
      for (const [capability, decision] of Object.entries(row) as [Capability, Decision][]) {
        const current = levels[level][zone][capability];
        if (DECISION_RANK[decision] > DECISION_RANK[current]) levels[level][zone][capability] = decision;
      }
    }
  }
  return { ...config, levels, approval: { ...config.approval, ...cap.approval }, access };
}

/** The level an access row allows at most (a stricter one stands). */
export function capLevel(level: LevelName, access: AccessName | undefined): LevelName {
  if (!access) return level;
  const max = ACCESS_CAPS[access].maxLevel;
  return LEVELS.indexOf(level) > LEVELS.indexOf(max) ? max : level;
}

export const DEFAULT_LEVELS: Record<LevelName, LevelMatrix> = {
  "read-only": {
    workspace: { read: "allow", write: "elevate" },
    external: { read: "allow", write: "elevate" },
    sensitive: { read: "elevate", write: "elevate" },
  },
  standard: STANDARD,
  "full-access": {
    workspace: { read: "allow", write: "allow" },
    external: { read: "allow", write: "allow" },
    sensitive: { read: "allow", write: "allow" },
  },
};

/**
 * Model first for every kind of request (round 3, 2026-11-23): the reviewing
 * model decides, and asks the owner only with a concrete concern. Writes to
 * Cypher's own data (`self.write`) and protected files (`protected.write`)
 * are dangers it approves once, never remembered; only the floor (floor.ts:
 * the permission system's own files, a secret leaving the machine, no
 * reviewing model) asks without it. The owner may set any kind to `ask`.
 */
export const DEFAULT_APPROVAL: Record<string, ApprovalMode> = {
  "external.write": "assisted",
  "protected.write": "assisted",
  "self.write": "assisted",
  "sensitive.read": "assisted",
  "sensitive.write": "assisted",
  network: "assisted",
  tools: "assisted",
  escalate: "assisted",
};

export function defaultConfig(agentDir?: string): PermissionsConfig {
  return {
    version: 1,
    defaultLevel: "standard",
    levels: structuredClone(DEFAULT_LEVELS),
    approval: { ...DEFAULT_APPROVAL },
    // Per attempt; core.ts asks once more when it times out (`JUDGE_ATTEMPTS`).
    judge: { model: null, timeoutMs: 60_000 },
    ask: { timeoutMs: null },
    sensitive: [...DEFAULT_SENSITIVE],
    protected: [...DEFAULT_PROTECTED],
    self: selfPatterns(agentDir),
    permissionSystem: permissionSystemPatterns(agentDir),
    writableSupport: [...DEFAULT_WRITABLE_SUPPORT],
    envScrub: [...DEFAULT_ENV_SCRUB],
    network: { localBinding: true, unixSockets: [], mode: "open", allowDomains: [...DEFAULT_ALLOW_DOMAINS] },
    tools: { mcp: "allow", overrides: {} },
    protectedTargets: [...DEFAULT_PROTECTED_TARGETS],
    inspect: [],
    rules: [],
    commands: [],
  };
}

const DECISIONS: readonly Decision[] = ["allow", "elevate", "deny"];
const MODES: readonly ApprovalMode[] = ["deny", "ask", "assisted"];
const LEVELS: readonly LevelName[] = ["read-only", "standard", "full-access"];
const ZONES: readonly Zone[] = ["workspace", "external", "sensitive"];

/** Higher is stricter. */
const DECISION_RANK: Record<Decision, number> = { allow: 0, elevate: 1, deny: 2 };
const MODE_RANK: Record<ApprovalMode, number> = { assisted: 0, ask: 1, deny: 2 };

export type Json = Record<string, unknown>;

function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string" && item.trim() !== "") : [];
}

/** `{ "add": [...], "remove": [...] }` edits a default list; a bare array adds. */
function editList(base: string[], value: unknown): string[] {
  if (Array.isArray(value)) return [...new Set([...base, ...strings(value)])];
  if (!isObject(value)) return base;
  const remove = new Set(strings(value.remove));
  return [...new Set([...base.filter((item) => !remove.has(item)), ...strings(value.add)])];
}

function applyLevels(target: Record<LevelName, LevelMatrix>, value: unknown, tightenOnly: boolean): void {
  if (!isObject(value)) return;
  for (const level of LEVELS) {
    const matrix = value[level];
    if (!isObject(matrix)) continue;
    for (const zone of ZONES) {
      const cell = matrix[zone];
      if (!isObject(cell)) continue;
      for (const capability of ["read", "write"] as const) {
        const decision = cell[capability];
        if (typeof decision !== "string" || !DECISIONS.includes(decision as Decision)) continue;
        const current = target[level][zone][capability];
        if (tightenOnly && DECISION_RANK[decision as Decision] < DECISION_RANK[current]) continue;
        target[level][zone][capability] = decision as Decision;
      }
    }
  }
}

function applyApproval(target: Record<string, ApprovalMode>, value: unknown, tightenOnly: boolean): void {
  if (!isObject(value)) return;
  for (const [key, mode] of Object.entries(value)) {
    if (typeof mode !== "string" || !MODES.includes(mode as ApprovalMode)) continue;
    const current = target[key] ?? "ask";
    if (tightenOnly && MODE_RANK[mode as ApprovalMode] < MODE_RANK[current]) continue;
    target[key] = mode as ApprovalMode;
  }
}

function applyToolOverrides(target: Record<string, Decision>, value: unknown, tightenOnly: boolean, base: Decision): void {
  if (!isObject(value)) return;
  for (const [tool, decision] of Object.entries(value)) {
    if (typeof decision !== "string" || !DECISIONS.includes(decision as Decision)) continue;
    const current = target[tool] ?? base;
    if (tightenOnly && DECISION_RANK[decision as Decision] < DECISION_RANK[current]) continue;
    target[tool] = decision as Decision;
  }
}

/** Merge the user's file over the defaults. Unknown or malformed fields are ignored. */
export function mergeUserConfig(base: PermissionsConfig, raw: unknown): PermissionsConfig {
  const config = structuredClone(base);
  if (!isObject(raw)) return config;
  if (typeof raw.defaultLevel === "string" && LEVELS.includes(raw.defaultLevel as LevelName)) {
    config.defaultLevel = raw.defaultLevel as LevelName;
  }
  applyLevels(config.levels, raw.levels, false);
  applyApproval(config.approval, raw.approval, false);
  if (isObject(raw.judge)) {
    if (typeof raw.judge.model === "string" || raw.judge.model === null) config.judge.model = raw.judge.model || null;
    if (typeof raw.judge.timeoutMs === "number" && raw.judge.timeoutMs > 0) config.judge.timeoutMs = raw.judge.timeoutMs;
  }
  if (isObject(raw.ask)) {
    const timeout = raw.ask.timeoutMs;
    if (timeout === null || (typeof timeout === "number" && timeout > 0)) config.ask.timeoutMs = timeout;
  }
  config.sensitive = editList(config.sensitive, raw.sensitive);
  config.protected = editList(config.protected, raw.protected);
  config.writableSupport = editList(config.writableSupport, raw.writableSupport);
  config.envScrub = editList(config.envScrub, raw.envScrub);
  // The self-protection list cannot be edited: removing it would let the
  // agent rewrite its own policy.
  if (isObject(raw.network)) {
    if (typeof raw.network.localBinding === "boolean") config.network.localBinding = raw.network.localBinding;
    config.network.unixSockets = strings(raw.network.unixSockets);
    if (raw.network.mode === "open" || raw.network.mode === "filtered") config.network.mode = raw.network.mode;
    config.network.allowDomains = editList(config.network.allowDomains, raw.network.allowDomains);
  }
  if (isObject(raw.tools)) {
    if (typeof raw.tools.mcp === "string" && DECISIONS.includes(raw.tools.mcp as Decision)) {
      config.tools.mcp = raw.tools.mcp as Decision;
    }
    applyToolOverrides(config.tools.overrides, raw.tools.overrides, false, config.tools.mcp);
  }
  if (Array.isArray(raw.commands)) config.commands = raw.commands.filter(isCommandRule);
  config.protectedTargets = editList(config.protectedTargets, raw.protectedTargets);
  if (Array.isArray(raw.inspect)) config.inspect = raw.inspect.filter((pattern): pattern is string[] => patternError(pattern) === undefined);
  if (Array.isArray(raw.rules)) {
    config.rules = raw.rules.filter(
      (rule): rule is Rule =>
        isObject(rule) &&
        (rule.capability === "read" || rule.capability === "write") &&
        typeof rule.path === "string" &&
        (rule.path.startsWith("/") || rule.path.startsWith("tool:") || rule.path.startsWith("net:")) &&
        (rule.project === undefined || typeof rule.project === "string"),
    );
  }
  return config;
}

/** A project's file can add sensitive/protected patterns and make decisions stricter, nothing else. */
export function mergeProjectConfig(base: PermissionsConfig, raw: unknown): PermissionsConfig {
  const config = structuredClone(base);
  if (!isObject(raw)) return config;
  const additions = (value: unknown) => (Array.isArray(value) ? strings(value) : isObject(value) ? strings(value.add) : []);
  // An exception (`!pattern`) would widen access, so a project cannot add one.
  const tighten = (list: string[], value: unknown) => [
    ...new Set([...list, ...additions(value).filter((pattern) => !pattern.startsWith("!"))]),
  ];
  config.sensitive = tighten(config.sensitive, raw.sensitive);
  config.protected = tighten(config.protected, raw.protected);
  config.protectedTargets = tighten(config.protectedTargets, raw.protectedTargets);
  applyLevels(config.levels, raw.levels, true);
  applyApproval(config.approval, raw.approval, true);
  // A project may ask for the filtered network, never for the open one.
  if (isObject(raw.network) && raw.network.mode === "filtered") config.network.mode = "filtered";
  if (isObject(raw.tools)) {
    if (typeof raw.tools.mcp === "string" && DECISIONS.includes(raw.tools.mcp as Decision)) {
      if (DECISION_RANK[raw.tools.mcp as Decision] > DECISION_RANK[config.tools.mcp]) {
        config.tools.mcp = raw.tools.mcp as Decision;
      }
    }
    applyToolOverrides(config.tools.overrides, raw.tools.overrides, true, config.tools.mcp);
  }
  // A project can make commands ask or never run, not run outside the sandbox.
  if (Array.isArray(raw.commands)) {
    config.commands.push(...raw.commands.filter((rule) => isCommandRule(rule) && rule.decision !== "allow"));
  }
  return config;
}

function readJson(path: string): unknown {
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return undefined;
  }
}

/**
 * The master switch. On unless the user's file says `"enabled": false`:
 * a missing or unreadable file, or a missing or non-boolean `enabled`, is on
 * (since the Runtime after 1.10.0.1; before, only `true` turned it on). Only the user's
 * file decides; a project's file cannot turn it off. The engine applies the
 * same rule (`crates/engine/src/pi/permissions.rs` `control_enabled`), pinned
 * by `protocol/vectors/permission-control-v1.json`.
 */
export function permissionControlEnabled(agentDir: string): boolean {
  return controlEnabledIn(readJson(join(agentDir, CONFIG_FILE)));
}

/** The switch's rule over the parsed user file (`undefined`: missing or unreadable). */
export function controlEnabledIn(raw: unknown): boolean {
  return !(isObject(raw) && raw.enabled === false);
}

export interface LoadedConfig {
  config: PermissionsConfig;
  /** Problems worth showing in `/perm`; the config still loads. */
  warnings: string[];
}

export function loadConfig(agentDir: string, projectRoots: readonly string[]): LoadedConfig {
  const warnings: string[] = [];
  const userPath = join(agentDir, CONFIG_FILE);
  let config = defaultConfig(agentDir);
  if (existsSync(userPath)) {
    const raw = readJson(userPath);
    if (raw === undefined) warnings.push(`${userPath} is not valid JSON; using the defaults`);
    config = mergeUserConfig(config, raw);
  }
  for (const root of projectRoots) {
    const projectPath = join(root, PROJECT_CONFIG_FILE);
    if (!existsSync(projectPath)) continue;
    const raw = readJson(projectPath);
    if (raw === undefined) warnings.push(`${projectPath} is not valid JSON; ignored`);
    config = mergeProjectConfig(config, raw);
  }
  return { config, warnings };
}

/** Append one persistent rule to the user's file, keeping everything else as written. */
export function appendRule(agentDir: string, rule: Rule): void {
  appendTo(agentDir, "rules", rule);
}

/** Append one command rule ("Always allow" outside the sandbox) to the user's file. */
export function appendCommandRule(agentDir: string, rule: CommandRule): void {
  appendTo(agentDir, "commands", rule);
}

function appendTo(agentDir: string, key: "rules" | "commands", entry: Rule | CommandRule): void {
  editUserConfig(agentDir, (root) => {
    const list = Array.isArray(root[key]) ? (root[key] as unknown[]) : [];
    list.push(entry);
    root[key] = list;
  });
}

/** Edit the user's file in place, keeping everything the edit does not touch; under the file's lock (`withFileLock`), as the engine's writers are. */
export function editUserConfig(agentDir: string, edit: (root: Json) => void, onWait?: () => void): void {
  const path = join(agentDir, CONFIG_FILE);
  mkdirSync(dirname(path), { recursive: true });
  withFileLock(
    path,
    () => {
      const raw = readJson(path);
      const root: Json = isObject(raw) ? raw : { version: 1 };
      edit(root);
      const temporary = `${path}.tmp-${process.pid}`;
      writeFileSync(temporary, `${JSON.stringify(root, null, 2)}\n`, { mode: 0o600 });
      renameSync(temporary, path);
    },
    onWait,
  );
}

/**
 * The lock every writer of the permission settings file takes, the engine's too (protocol/vectors/permissions-lock-v1.json;
 * crates/engine/src/pi/permissions.rs `FileLock`): `<file>.lock`, made exclusively, holding `{pid, token, at, by}`.
 */
export const FILE_LOCK = { suffix: ".lock", staleMs: 10_000, pollMs: 10, timeoutMs: 15_000 } as const;

type LockBody = { pid?: unknown; token?: unknown; at?: unknown; by?: unknown };

/** Whether a lock a waiting writer finds is stale: its holder is gone, or it is older than `staleMs` (by `at`, else by `mtime`). */
export function lockIsStale(body: LockBody | undefined, mtime: number, now: number, alive: (pid: number) => boolean): boolean {
  const pid = typeof body?.pid === "number" ? body.pid : undefined;
  if (pid !== undefined && !alive(pid)) return true;
  const at = typeof body?.at === "number" ? body.at : mtime;
  return now - at > FILE_LOCK.staleMs;
}

function processAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    // EPERM: the process exists, as another user.
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
}

const SLEEPER = new Int32Array(new SharedArrayBuffer(4));

/** Run `write` holding `<path>.lock` (`FILE_LOCK`); throws when a live writer holds it past `timeoutMs`. */
export function withFileLock<T>(path: string, write: () => T, onWait?: () => void): T {
  const lock = `${path}${FILE_LOCK.suffix}`;
  const token = `${process.pid}-${randomBytes(8).toString("hex")}`;
  const deadline = Date.now() + FILE_LOCK.timeoutMs;
  for (;;) {
    try {
      writeFileSync(lock, JSON.stringify({ pid: process.pid, token, at: Date.now(), by: "runtime" }), { flag: "wx", mode: 0o600 });
      break;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    }
    let body: LockBody | undefined;
    let mtime = Date.now();
    try {
      mtime = statSync(lock).mtimeMs;
      const parsed = JSON.parse(readFileSync(lock, "utf8"));
      body = isObject(parsed) ? parsed : undefined;
    } catch {
      // Gone already, or torn: judged by its mtime.
    }
    if (lockIsStale(body, mtime, Date.now(), processAlive)) {
      try {
        unlinkSync(lock);
      } catch {
        // Another waiter broke it first.
      }
      continue;
    }
    if (Date.now() > deadline) throw new Error(`${path} is being written by another process (${lock}); try again`);
    onWait?.();
    Atomics.wait(SLEEPER, 0, 0, FILE_LOCK.pollMs);
  }
  try {
    return write();
  } finally {
    try {
      const held = JSON.parse(readFileSync(lock, "utf8")) as LockBody;
      if (held.token === token) unlinkSync(lock);
    } catch {
      // Broken as stale by another writer: theirs now.
    }
  }
}

/** The user's file as written, for a migration. */
export function readUserConfig(agentDir: string): Json | undefined {
  const raw = readJson(join(agentDir, CONFIG_FILE));
  return isObject(raw) ? raw : undefined;
}

const LEVEL_FROM_SANDBOX: Record<string, LevelName> = {
  "read-only": "read-only",
  "workspace-write": "standard",
  "danger-full-access": "full-access",
};

/** The chat's level from Cypher's per-chat sandbox setting, else the configured default. */
export function resolveLevel(env: string | undefined, config: PermissionsConfig): LevelName {
  if (env && LEVEL_FROM_SANDBOX[env]) return LEVEL_FROM_SANDBOX[env];
  if (env && LEVELS.includes(env as LevelName)) return env as LevelName;
  return config.defaultLevel;
}

/**
 * How a kind of request is decided: as the owner's settings say, model first
 * by default. What could switch every check off (the permission system's own
 * files) is the floor's (floor.ts), whatever a mode says; a write to the rest
 * of Cypher's own data or to a protected file is a danger the model may
 * approve once (round 3: before, both were a human's alone).
 */
export function approvalMode(config: PermissionsConfig, key: string): ApprovalMode {
  return config.approval[key] ?? DEFAULT_APPROVAL[key] ?? "ask";
}
