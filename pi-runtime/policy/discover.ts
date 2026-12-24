/**
 * Concrete paths for the OS sandbox. Landstrip takes exact paths (a glob is
 * expanded once per launch by walking the tree, seconds on a large repo), so
 * the patterns are resolved here instead:
 *
 * - `~/x` and `<root>/x`: the path itself; `~/x/**` and `<root>/x/**` its
 *   directory. Missing paths are kept for write rules (creating the file must
 *   be denied too) and dropped for read rules.
 * - a `*` inside one component: expanded by reading that directory.
 * - patterns that match anywhere: ripgrep's parallel walker over the workspace roots on
 *   every command (about 0.1 s for 100k files), and over the home directory
 *   through a cached index refreshed in the background.
 */

import { spawn } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync, mkdirSync, renameSync } from "node:fs";
import type { Dirent } from "node:fs";
import { readdir } from "node:fs/promises";
import { homedir } from "node:os";
import { delimiter, dirname, isAbsolute, join, relative, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { hostEnv } from "./host.ts";
import { globBase, globToRegExp, hasGlob } from "./glob.ts";
import { expandPattern, isUnder, matchPatterns, compilePatterns } from "./paths.ts";
import { CONSENT_HOME_FOLDERS, PROTECTED_HOME_FOLDERS } from "./protected-home.ts";

export interface SplitPatterns {
  /** Anywhere patterns without the leading `**` and `/`. */
  anywhere: string[];
  absolute: string[];
  exceptions: string[];
}

export function splitPatterns(patterns: readonly string[], roots: readonly string[], home: string): SplitPatterns {
  const out: SplitPatterns = { anywhere: [], absolute: [], exceptions: [] };
  for (const pattern of patterns) {
    for (const expanded of expandPattern(pattern, roots, home)) {
      if (expanded.startsWith("!")) out.exceptions.push(expanded.slice(1));
      else if (expanded.startsWith("**/")) out.anywhere.push(expanded.slice(3));
      else out.absolute.push(expanded);
    }
  }
  return out;
}

function exists(path: string): boolean {
  try {
    statSync(path);
    return true;
  } catch {
    return false;
  }
}

/** Expand globs inside single path components (`~/.cypher*` and the like) by reading directories. */
function expandComponents(pattern: string): string[] {
  const parts = pattern.split(sep).filter(Boolean);
  let current: string[] = [sep];
  for (const part of parts) {
    const next: string[] = [];
    for (const base of current) {
      if (!hasGlob(part)) {
        next.push(join(base, part));
        continue;
      }
      const regex = globToRegExp(part);
      let names: string[] = [];
      try {
        names = readdirSync(base);
      } catch {
        continue;
      }
      for (const name of names) if (regex.test(name)) next.push(join(base, name));
    }
    current = next;
    if (current.length === 0) break;
  }
  return current;
}

/**
 * Resolve one absolute pattern. `/**` at the end yields its directory; a `**`
 * elsewhere is left to ripgrep (returned as `deferred`).
 */
export function expandAbsolute(pattern: string, includeMissing: boolean): { paths: string[]; deferred?: { base: string; glob: string } } {
  let body = pattern;
  if (body.endsWith("/**")) body = body.slice(0, -3);
  if (body.includes("**")) {
    const base = globBase(body);
    return { paths: [], deferred: { base, glob: relative(base, pattern) } };
  }
  const candidates = hasGlob(body) ? expandComponents(body) : [body];
  return { paths: includeMissing ? candidates : candidates.filter(exists) };
}

let cachedRg: string | null | undefined;

/** Pi's managed ripgrep in the agent dir, else one on PATH. */
export function findRipgrep(agentDir: string | undefined): string | undefined {
  if (cachedRg !== undefined) return cachedRg ?? undefined;
  const candidates = [
    ...(agentDir ? [join(agentDir, "bin", "rg")] : []),
    ...(process.env.PATH ?? "").split(delimiter).filter(Boolean).map((dir) => join(dir, "rg")),
  ];
  cachedRg = candidates.find((candidate) => existsSync(candidate)) ?? null;
  return cachedRg ?? undefined;
}

/** For testing. */
export function resetRipgrepCache(): void {
  cachedRg = undefined;
}

/** Fetches ripgrep when none is found; resolves to its path, or undefined when it could not be had. */
export type RipgrepFetch = () => Promise<string | undefined>;

/**
 * Pi's own tool fetch: `ensureTool("rg")` from Pi's tool manager (`dist/utils/tools-manager.js` in Pi's
 * package dir, `PI_PACKAGE_DIR`), the one Pi's `grep` tool calls on first use. Its source (ripgrep's
 * GitHub releases), its offline switch (`PI_OFFLINE`) and its install dir (`<agentDir>/bin`, where
 * `findRipgrep` looks first) are Pi's. Undefined when the package dir has no such module.
 */
export function piRipgrepFetch(packageDir: string | undefined = hostEnv().PI_PACKAGE_DIR ?? process.env.PI_PACKAGE_DIR): RipgrepFetch | undefined {
  if (!packageDir) return undefined;
  const module = join(packageDir, "dist", "utils", "tools-manager.js");
  if (!existsSync(module)) return undefined;
  return async () => {
    const { ensureTool } = (await import(pathToFileURL(module).href)) as {
      ensureTool(tool: "rg", onStatus?: (status: { type: string; message: string }) => void): Promise<string | undefined>;
    };
    return ensureTool("rg", (status) => process.stderr.write(`cypher-permissions: ${status.message}\n`));
  };
}

/** One fetch per agent dir and process: a failed one (offline) is not retried until the next process. */
const ripgrepFetches = new Map<string, Promise<string | undefined>>();

/**
 * ripgrep for the sensitive-file discovery: the one `findRipgrep` finds, else `fetch`'s (once per
 * process), waited for at most `waitMs`; past that the fetch goes on and a later call gets it. On a
 * fresh agent dir with no ripgrep on PATH (an engine started by launchd) the first home index was
 * built by the walk without ripgrep, where some listings block until its 60 s cap
 * (docs/development/scan-and-todo-2.md).
 */
export async function ripgrepFor(agentDir: string, fetch: RipgrepFetch | undefined, waitMs: number): Promise<string | undefined> {
  const found = findRipgrep(agentDir);
  if (found || !fetch) return found;
  let pending = ripgrepFetches.get(agentDir);
  if (!pending) {
    pending = fetch()
      .catch(() => undefined)
      .then((path) => {
        resetRipgrepCache();
        return findRipgrep(agentDir) ?? (path && isAbsolute(path) && existsSync(path) ? path : undefined);
      });
    ripgrepFetches.set(agentDir, pending);
  }
  if (waitMs <= 0) return undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const waited = new Promise<undefined>((resolve) => {
    timer = setTimeout(resolve, waitMs);
    timer.unref?.();
  });
  try {
    return await Promise.race([pending, waited]);
  } finally {
    clearTimeout(timer);
  }
}

/** For testing. */
export function resetRipgrepFetches(): void {
  ripgrepFetches.clear();
}

/**
 * What the home index leaves out besides the protected folders: caches, by directory name wherever
 * it appears (`names`) or as one folder of the home directory (`folders`, relative to it).
 */
const HOME_CACHES = {
  names: ["node_modules", ".npm", ".cache", ".rustup", ".pnpm-store"],
  folders: ["Library/Caches", ".Trash", ".cargo/registry", "go/pkg/mod", ".gradle/caches"],
  // Generated trees wherever they are (a `/` anchors to each walked root, `**/` makes it anywhere): a
  // repository's object store and LFS cache (content-addressed, never a named secret), and Rust/Xcode
  // build output. A home full of worktrees with `target/` kept the first index walking past 60 s (audit A3).
  trees: ["**/.git/objects", "**/.git/lfs", "**/target/debug", "**/target/release", "**/target/*/debug", "**/target/*/release", "**/DerivedData"],
} as const;

/** The protected folders (`protected-home.ts`) of a home directory, as absolute paths. */
export function protectedHomeDirs(home: string): string[] {
  return PROTECTED_HOME_FOLDERS.map((row) => join(home, row.path));
}

/** How the home index is walked: the protected folders and the caches left out. */
export function homeWalkSkips(home: string): { exclude: string[]; skipDirs: string[] } {
  return { exclude: [...HOME_CACHES.names, ...HOME_CACHES.trees], skipDirs: [...protectedHomeDirs(home), ...HOME_CACHES.folders.map((folder) => join(home, folder))] };
}

/** The consent-guarded folders (`CONSENT_HOME_FOLDERS`) of a home directory that exist, on macOS (none elsewhere). */
export function consentHomeDirs(home: string, platform: NodeJS.Platform = process.platform): string[] {
  if (platform !== "darwin") return [];
  return CONSENT_HOME_FOLDERS.map((row) => join(home, row.path)).filter(exists);
}

/** How long a consent-guarded folder's listing may take before a home walk leaves it out (agy round 7 A3). */
export const CONSENT_PROBE_MS = 1_000;

/** Whether `dir` can be listed within `timeoutMs`. */
export type ListingProbe = (dir: string, timeoutMs: number) => Promise<boolean>;

/**
 * Lists `dir` from a child process (`/bin/ls -f`), killed at `timeoutMs`: a listing that blocks in
 * the kernel on a consent prompt nobody can answer holds that child, never one of this process's
 * own I/O threads (four such folders would hold all of libuv's default four). False when it did not
 * answer in time or could not list it (no consent, gone).
 */
export const probeListing: ListingProbe = (dir, timeoutMs) =>
  new Promise((resolveAnswer) => {
    let settled = false;
    const settle = (answer: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolveAnswer(answer);
    };
    const child = spawn("/bin/ls", ["-f", "--", dir], { stdio: "ignore" });
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      settle(false);
    }, timeoutMs);
    child.on("error", () => settle(false));
    child.on("exit", (code) => settle(code === 0));
  });

/** A path as a literal ripgrep glob. */
function globLiteral(path: string): string {
  return path.replace(/[\\*?[\]{}!]/g, (char) => `\\${char}`);
}

/** A glob relative to `root` as ripgrep matches it whatever its working directory: `**<root>/<glob>`. */
export function rootedGlob(root: string, glob: string): string {
  const base = globLiteral(root.endsWith(sep) ? root.slice(0, -1) : root);
  return `**${base}/${glob.startsWith("/") ? glob.slice(1) : glob}`;
}

export interface ListOptions {
  rg?: string;
  /** Directory names never walked into, wherever they appear (no `/`), e.g. `node_modules`; or `**` + `/a/b` for such a path anywhere. */
  exclude?: readonly string[];
  /**
   * Absolute directories never walked into, by either walk. Default: the home directory's
   * protected folders (`protected-home.ts`), so no walk under it ever lists them.
   */
  skipDirs?: readonly string[];
  signal?: AbortSignal;
  timeoutMs?: number;
  /** Called when `timeoutMs` cut the listing short: what came back is part of the matches (audit A3). */
  onIncomplete?: () => void;
  /** For tests: how the walk without ripgrep lists one directory (default `fs/promises` readdir). */
  readdir?: (dir: string) => Promise<Dirent[]>;
}

/** Files under `roots` matching any of `globs` (gitignore-style, relative to each root). */
export async function listMatching(globs: readonly string[], roots: readonly string[], options: ListOptions): Promise<string[]> {
  const existing = roots.filter(exists);
  if (globs.length === 0 || existing.length === 0) return [];
  // Only the skipped directories inside a walked root matter (and a root inside one is not walked).
  const skipDirs = (options.skipDirs ?? protectedHomeDirs(homedir())).filter((dir) => existing.some((root) => isUnder(dir, root)));
  const walked = existing.filter((root) => !skipDirs.some((dir) => isUnder(root, dir)));
  if (walked.length === 0) return [];
  if (!options.rg) return walkMatching(globs, walked, new Set(skipDirs), options);
  // `--line-buffered`: each path reaches the pipe as it is found. Block-buffered (ripgrep's default on a
  // pipe) a run that is stopped at the timeout, behind one listing that never returns (a consent prompt
  // nobody answers, under launchd), lost every match it had: a launchd dev instance's first home index
  // came back empty (docs/development/scan-and-todo-2.md). What was found is kept, as the walk keeps it.
  const args = ["--files", "--hidden", "--no-ignore", "--no-messages", "--no-config", "--null", "--line-buffered"];
  // ripgrep anchors a glob with a `/` to its working directory, not to the roots given to it (so a
  // root-relative `Library/Caches` matched nothing), and an absolute one too unless it starts
  // with `**`. So a glob with a `/` (relative to each root, as the walk without ripgrep reads it)
  // goes in once per root, absolute behind `**`: a deferred `<base>/*/keys/**` matched nothing.
  for (const glob of globs) {
    if (!glob.includes("/")) args.push("--glob", glob);
    else for (const root of walked) args.push("--glob", rootedGlob(root, glob));
  }
  for (const glob of options.exclude ?? []) args.push("--glob", `!${glob}`);
  // A matching directory is not even opened.
  for (const dir of skipDirs) args.push("--glob", `!**${globLiteral(dir)}`);
  args.push("--", ...walked);
  return new Promise((resolvePaths) => {
    const child = spawn(options.rg!, args, { stdio: ["ignore", "pipe", "ignore"] });
    const chunks: Buffer[] = [];
    const timer = options.timeoutMs
      ? setTimeout(() => {
          options.onIncomplete?.();
          child.kill();
        }, options.timeoutMs)
      : undefined;
    const onAbort = () => child.kill();
    options.signal?.addEventListener("abort", onAbort, { once: true });
    child.stdout.on("data", (chunk: Buffer) => chunks.push(chunk));
    const finish = () => {
      if (timer) clearTimeout(timer);
      options.signal?.removeEventListener("abort", onAbort);
      resolvePaths(Buffer.concat(chunks).toString("utf8").split("\0").filter(Boolean));
    };
    child.on("error", finish);
    child.on("close", finish);
  });
}

/**
 * Fallback without ripgrep: a bounded recursive walk, bounded in time as ripgrep is (`timeoutMs`,
 * `signal`: what was found so far). Asynchronous on purpose: a directory whose listing blocks in
 * the kernel (macOS privacy consent for ~/Library's protected folders, a stalled mount) must not
 * freeze the process. The synchronous walk it replaces froze the agy driver's event loop for
 * good on a fresh agent dir with no ripgrep (live agy-round4, docs/development/scan-and-todo.md).
 *
 * Breadth-first, with WALK_PARALLEL listings in flight: one listing that blocks (a consent prompt
 * nobody answers for Desktop or Documents) holds one slot until the timeout, not the walk, and
 * the shallow places where keys live (~/.ssh, ~/.aws, a project's .env) come first. Depth-first
 * and one listing at a time, a launchd-run dev instance's home index came back empty: the walk
 * waited out its timeout on one folder before reaching ~/.ssh (docs/development/scan-and-todo.md).
 */
const WALK_PARALLEL = 8;

async function walkMatching(globs: readonly string[], roots: readonly string[], skipDirs: ReadonlySet<string>, options: ListOptions): Promise<string[]> {
  const matchers = globs.map((glob) => globToRegExp(glob.includes("/") ? `/${glob}` : `/**/${glob}`));
  // As ripgrep reads an exclusion without `/`: that name wherever it appears.
  const skips = (options.exclude ?? []).map((glob) => globToRegExp(glob.includes("/") ? `/${glob}` : `/**/${glob}`));
  const list = options.readdir ?? ((dir: string) => readdir(dir, { withFileTypes: true }));
  const found: string[] = [];
  let budget = 200_000;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let onAbort: (() => void) | undefined;
  const STOP = Symbol("stop");
  const queue = roots.map((root) => ({ dir: root, root }));
  let head = 0;
  let inFlight = 0;
  const stopped = new Promise<typeof STOP>((resolve) => {
    onAbort = () => resolve(STOP);
    if (options.timeoutMs)
      timer = setTimeout(() => {
        // Cut short with directories left: the matches are partial. (A walk that finished just now had nothing left.)
        if (head < queue.length || inFlight > 0) options.onIncomplete?.();
        onAbort!();
      }, options.timeoutMs);
    if (options.signal?.aborted) onAbort();
    else options.signal?.addEventListener("abort", onAbort, { once: true });
  });
  let done = false;
  let waiting: (() => void)[] = [];
  const wake = () => {
    const all = waiting;
    waiting = [];
    for (const resolve of all) resolve();
  };
  void stopped.then(() => {
    done = true;
    wake();
  });
  const worker = async () => {
    while (!done && budget > 0) {
      if (head >= queue.length) {
        if (inFlight === 0) break;
        await new Promise<void>((resolve) => waiting.push(resolve));
        continue;
      }
      const { dir, root } = queue[head++];
      inFlight++;
      let entries: Dirent[] | typeof STOP;
      try {
        entries = await Promise.race([list(dir), stopped]);
      } catch {
        entries = [];
      } finally {
        inFlight--;
      }
      if (entries === STOP) break;
      for (const entry of entries) {
        if (--budget <= 0) break;
        const path = join(dir, entry.name);
        const rel = `/${relative(root, path)}`;
        if (skipDirs.has(path) || skips.some((skip) => skip.test(rel))) continue;
        if (entry.isDirectory()) queue.push({ dir: path, root });
        else if (matchers.some((matcher) => matcher.test(rel))) found.push(path);
      }
      wake();
    }
    done = done || (head >= queue.length && inFlight === 0) || budget <= 0;
    wake();
  };
  try {
    await Promise.all(Array.from({ length: WALK_PARALLEL }, worker));
    return [...found];
  } finally {
    if (timer) clearTimeout(timer);
    if (onAbort) options.signal?.removeEventListener("abort", onAbort);
  }
}

/**
 * For an anywhere pattern ending in `/**` (`.git/hooks/**`), the denied root is
 * the matching directory, not each file in it (a new file there is denied too).
 */
export function anchorDirectories(files: readonly string[], anywhere: readonly string[]): string[] {
  const dirPatterns = anywhere.filter((glob) => glob.endsWith("/**")).map((glob) => globToRegExp(`/**/${glob.slice(0, -3)}`));
  const filePatterns = anywhere.filter((glob) => !glob.endsWith("/**")).map((glob) => globToRegExp(`/**/${glob}`));
  const out = new Set<string>();
  for (const file of files) {
    if (filePatterns.some((pattern) => pattern.test(file))) out.add(file);
    if (dirPatterns.length === 0) continue;
    let ancestor = dirname(file);
    const chain: string[] = [];
    while (ancestor !== dirname(ancestor)) {
      chain.unshift(ancestor);
      ancestor = dirname(ancestor);
    }
    const dir = chain.find((candidate) => dirPatterns.some((pattern) => pattern.test(candidate)));
    if (dir) out.add(dir);
  }
  return [...out];
}

/** Turn anywhere patterns into ripgrep globs: a `/**` suffix lists the files beneath. */
export function ripgrepGlobs(anywhere: readonly string[]): string[] {
  return anywhere.map((glob) => (glob.includes("/") ? `**/${glob}` : glob));
}

export interface HomeIndex {
  createdAt: number;
  key: string;
  files: string[];
  /** The walk hit its timeout: the files are some of the matches, not all. Refreshed, never trusted as fresh (audit A3). */
  partial?: boolean;
  /** Consent-guarded folders whose listing did not answer, left out of this walk (agy round 7 A3). */
  unreachable?: string[];
}

/** What a home index walk may be given, for tests: the walk's own options, and how consent folders are found and probed. */
export interface HomeWalkOptions extends Partial<ListOptions> {
  consentDirs?: readonly string[];
  probe?: ListingProbe;
}

const HOME_INDEX_MAX_AGE_MS = 10 * 60 * 1000;
/** How long one home walk may run. */
const HOME_INDEX_TIMEOUT_MS = 60_000;
/**
 * How long the first compile of an agent dir waits for its first home index. It used to wait the whole
 * walk (60 s on a large home, audit A3) before the first command ran; past this it goes on with the
 * files it has (core.ts `concretePaths`), never with a home-wide pattern: Landstrip would walk that at every
 * launch.
 */
export const FIRST_INDEX_WAIT_MS = 3_000;

/**
 * Sensitive files matched anywhere in the home directory (outside the
 * workspace), cached across Pi processes. A stale index is used as is and
 * refreshed in the background; secrets created elsewhere since then are
 * denied to file tools at once and to bash after the next refresh.
 */
export class HomeIndexCache {
  private readonly file: string;
  private readonly home: string;
  private refreshing: Promise<void> | undefined;

  private readonly list: HomeWalkOptions;

  /** `list`: for tests, the walk's options (`readdir`, `timeoutMs`, `consentDirs`, `probe`). */
  constructor(file: string, home: string, list: HomeWalkOptions = {}) {
    this.file = file;
    this.home = home;
    this.list = list;
  }

  read(key: string): HomeIndex | undefined {
    try {
      const index = JSON.parse(readFileSync(this.file, "utf8")) as HomeIndex;
      if (index.key !== key || !Array.isArray(index.files)) return undefined;
      return index;
    } catch {
      return undefined;
    }
  }

  isFresh(index: HomeIndex | undefined): boolean {
    return index !== undefined && !index.partial && Date.now() - index.createdAt < HOME_INDEX_MAX_AGE_MS;
  }

  /** Whether a refresh is running now (the first compile goes on without waiting for it). */
  get busy(): boolean {
    return this.refreshing !== undefined;
  }

  refresh(key: string, globs: readonly string[], rg: string | undefined): Promise<void> {
    this.refreshing ??= (async () => {
      let partial = false;
      const { consentDirs, probe, ...list } = this.list;
      // A consent folder that doesn't answer is left out before the walk starts, so the walk never
      // waits on it (it would block ripgrep's threads until the cut, and the index would be partial).
      const consent = consentDirs ?? consentHomeDirs(this.home);
      const answers = await Promise.all(consent.map((dir) => (probe ?? probeListing)(dir, CONSENT_PROBE_MS)));
      const unreachable = consent.filter((_, i) => !answers[i]);
      const skips = homeWalkSkips(this.home);
      const files = await listMatching(globs, [this.home], {
        rg,
        ...skips,
        timeoutMs: HOME_INDEX_TIMEOUT_MS,
        ...list,
        skipDirs: [...(list.skipDirs ?? skips.skipDirs), ...unreachable],
        onIncomplete: () => (partial = true),
      });
      const index: HomeIndex = { createdAt: Date.now(), key, files, ...(partial ? { partial: true } : {}), ...(unreachable.length > 0 ? { unreachable } : {}) };
      try {
        mkdirSync(dirname(this.file), { recursive: true });
        const temporary = `${this.file}.tmp-${process.pid}`;
        writeFileSync(temporary, JSON.stringify(index), { mode: 0o600 });
        renameSync(temporary, this.file);
      } catch {
        // A read-only agent dir only costs the cache.
      }
    })().finally(() => {
      this.refreshing = undefined;
    });
    return this.refreshing;
  }
}

/** Filter discovered paths through a list's `!` exceptions. */
export function dropExceptions(paths: readonly string[], exceptions: readonly string[], roots: readonly string[], home: string): string[] {
  if (exceptions.length === 0) return [...paths];
  const compiled = compilePatterns(exceptions, roots, home);
  return paths.filter((path) => matchPatterns(path, compiled) === undefined);
}

/** Paths in `paths` that fall under one of `roots`. */
export function within(paths: readonly string[], roots: readonly string[]): string[] {
  return paths.filter((path) => roots.some((root) => isUnder(path, root)));
}
