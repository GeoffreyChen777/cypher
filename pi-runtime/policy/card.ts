/**
 * The permission card (docs/design/permission-card.md, formal layout of docs/development/permission-card-2.md):
 * what a client shows above the unchanged buttons of a permission dialog, built from the facts the policy's ask
 * site established.
 *
 * `permissionCard(facts)` is pure. Every sentence comes from the tables below, written in English and Chinese:
 * `ACTIONS` (title, effect, reversibility by action kind), `PLACES` (where a path is), `REQUIRED_*` (the one rule
 * that made it ask), `CATEGORIES` (the header). The only model text is the agent's stated purpose and the
 * reviewing model's note, each verbatim behind a label saying whose words they are. Clients render
 * `card.text[card.lang]` and hold no templates. Pinned by `protocol/vectors/permission-card-v1.json`.
 *
 * Layout per language (`CardText`): `heading` ("Permission request") and `risk` (the category) head the card;
 * `title` is a noun phrase "action + object" (no tool name, no full path); `relation` holds the fixed fields, each
 * a row that opens with its label segment (Requested by, Target, Purpose, Effect, Reversibility); `why` is the
 * "Approval required: …" line under a rule; `fold` titles the folded details, which hold `details.body` under
 * `bodyLabel` and then the `more` rows (working directory, the lasting option's reach, the reviewer's note).
 * An older client that knows only risk/title/why/relation/fold still shows every field as a paragraph.
 */

import { ARTIFACT_TOOLS, ARTIFACTS_PREFIX } from "./claude-artifacts.ts";
import type { ArtifactUse } from "./claude-artifacts.ts";
import { answeredByConsent, CONCERNS } from "./judge.ts";
import type { Concern } from "./judge.ts";
import { globToRegExp } from "./glob.ts";
import { isMemoryPassFolder, isScratchFolder, isWorkspaceBotFolder } from "./scratch.ts";

/** The card's payload (§3). Strings, not enums, on the wire: an older client accepts a newer value. */
export interface PermissionCard {
  version: 1;
  lang: "en" | "zh";
  category: string;
  floor?: string;
  review?: "asked" | "unavailable" | "paused";
  /** Why no reviewing model decided (`unavailable`): none, auth, timeout, error, unreadable. */
  reviewCause?: string;
  concern?: string;
  text: { en: CardText; zh: CardText };
  targets: { kind: string; value: string; mark?: string }[];
  details: { body: Segment[]; change?: string };
  purpose?: string;
  owner?: { quote: string; source: string; match: "covered" | "not-mentioned" | "unknown" };
  judgeNote?: string;
  lasting?: CardLasting;
}

export interface CardText {
  /** The category's label (the header's second part). */
  risk: string;
  title: Segment[];
  /** "Approval required: <the rule>" (label segment first). */
  why: Segment[];
  /** The fixed fields, one row each, every row opening with its label segment. */
  relation: Segment[][];
  /** The fold's title ("Details"). */
  fold: Segment[];
  /** "Permission request": its presence says `relation` rows are label/value fields (formal layout). */
  heading: string;
  /** The label over `details.body` ("Command", "Path", "Input"). */
  bodyLabel: string;
  /** Rows inside the fold after the body, each opening with its label segment. */
  more: Segment[][];
}

export interface Segment {
  text: string;
  code?: true;
  label?: true;
  mark?: string;
}

export interface CardLasting {
  /** The button's own label ("Allow for this task", "Always in cypher"). */
  option: string;
  scope: "project" | "task" | "chat" | "always";
  patterns: string[];
}

/** One thing the request acts on, as the ask site read it (§8.1). */
export interface CardTarget {
  kind: string;
  /** As the owner knows it (the home directory as `~`). */
  value: string;
  /** As the request writes it, when that differs (a relative path, the full home path). */
  written?: string;
  action?: string;
  isDir?: boolean;
  remote?: string;
  mark?: string;
  /** `project` when the path is in the chat's project folders (the ask site knows; `PLACES` reads the rest). */
  place?: string;
  /** Bytes, when cheaply known at ask time (never walked for). */
  size?: number;
  /** Commits a push carries, when cheaply known. */
  commits?: number;
}

/** What an ask site knows (the vectors' `facts`; §8.1). */
export interface CardFacts {
  kind: "escalate" | "access" | "network" | "tool";
  tool: string;
  command?: string;
  /** The line's simple commands, as written. */
  commands?: string[];
  /** Where a command runs (the home directory as `~`). */
  cwd?: string;
  capability?: string;
  paths?: { path: string; zone?: string; guard?: string; match?: string; isDir?: boolean; exists?: boolean; place?: string }[];
  domain?: string;
  toolInput?: unknown;
  diff?: string;
  dangerous?: boolean;
  /** The classifier's finding: its words and the category its kind reads as (risk.ts `categoryOf`). */
  finding?: { kind?: string; category?: string };
  /** The grade actions of what the line does (grades.ts `gradesOf`: push-default, force-push, release …). */
  grades?: string[];
  floor?: { id: string; detail?: string };
  secret?: { name: string; pattern?: string; sink?: string; host?: string };
  targets?: CardTarget[];
  /** The grades say whether what it destroys can be undone (grades.ts); undefined: they don't say. */
  undoable?: boolean;
  /**
   * How the review went. `cause` (fixes 2026-12, item 3) says why no reviewing model decided, for an
   * `unavailable` state: "none" (no reviewing model set up or reachable here), "auth" (sign-in or quota),
   * "timeout", "error", "unreadable" (its answer could not be read). Absent: an older producer.
   */
  review?: { state: string; concern?: string; note?: string; cause?: string };
  /** Who asks: the runtime, its model, the session's name (what the host knows). */
  requester?: { runtime?: string; model?: string; session?: string };
  purpose?: string;
  reason?: string;
  /** The current plan step's words, when the session runs one (the purpose's last source). */
  step?: string;
  owner?: { words: { text: string; source: string }[]; checked: boolean; consent: { quote: string; source: string } | null };
  lasting?: CardLasting;
  /**
   * The project is a quick chat's scratch folder (scratch.ts): a `project` scope reads "in this chat", as the
   * option does ("Always in this chat"). Facts only, never on the wire.
   */
  projectIsChat?: boolean;
  /**
   * The project is a workspace bot's internal folder (config.ts `ownFolders` / scratch.ts `isWorkspaceBotFolder`):
   * a `project` scope reads "in this workspace" and bare commands run "in this workspace's folder".
   * Facts only, never on the wire.
   */
  projectIsWorkspace?: boolean;
  /** The floor holds it on every call: no kept option is ever used (§5.4). */
  asksEveryCall?: boolean;
  /** Why only this run can be approved (core.ts `onceOnly`). */
  onceOnly?: string;
  /** The tool table's row for a tool request (`toolCardRow`). */
  toolRow?: ToolRow;
}

type Lang = "en" | "zh";
type Words = Record<Lang, string>;

// --- Categories (the header) ------------------------------------------------------------

/** Each category's label: the header's second part. */
export const CATEGORIES: Readonly<Record<string, Words>> = {
  "leaves-machine": { en: "Data leaves this machine", zh: "数据离开本机" },
  "new-site": { en: "Network access", zh: "网络访问" },
  "deletes-outside": { en: "Delete outside project", zh: "项目外删除" },
  "deletes-remote": { en: "Remote deletion", zh: "远程删除" },
  deletes: { en: "Delete or overwrite", zh: "删除或覆盖" },
  "permission-system": { en: "Permission system change", zh: "权限系统变更" },
  "sensitive-read": { en: "Sensitive file read", zh: "敏感文件读取" },
  "sensitive-write": { en: "Sensitive file write", zh: "敏感文件写入" },
  "outside-read": { en: "Read outside project", zh: "项目外读取" },
  "outside-write": { en: "Write outside project", zh: "项目外写入" },
  "runs-later": { en: "Auto-run file change", zh: "自动运行文件变更" },
  "cypher-data": { en: "Cypher data change", zh: "Cypher 数据变更" },
  "machine-setup": { en: "System change", zh: "系统变更" },
  "other-task": { en: "Another task's resources", zh: "其他任务的资源" },
  unreadable: { en: "Unreadable code", zh: "无法解析的代码" },
  "outside-sandbox": { en: "Run outside sandbox", zh: "沙盒外运行" },
  "uses-tool": { en: "External tool", zh: "外部工具" },
};

/** §4.2 rule 1: the floor rows that say what a request is (the others say why it asks). */
const FLOOR_CATEGORIES: Readonly<Record<string, string>> = {
  "secret-off-machine": "leaves-machine",
  "permission-system": "permission-system",
  "other-task": "other-task",
};

/** §4.2 rule 3: the judge's concerns that say what the action is (judge.ts `CONCERN_TABLE`). */
const CONCERN_CATEGORIES: Readonly<Record<string, string>> = {
  "destroys-data": "deletes",
  "outside-audience": "leaves-machine",
  secret: "sensitive-read",
  "installed-app": "cypher-data",
  "system-change": "machine-setup",
  "opaque-code": "unreadable",
  "other-task": "other-task",
};

/** The floor rows a card names (`card.floor`); `no-judge` reads as the review's state instead. */
const CARD_FLOORS: ReadonlySet<string> = new Set(["secret-off-machine", "permission-system", "owner-rule", "owner-denied", "other-task"]);

/** §4.2 rule 4: what the request is by its kind, a file request by zone and guard. */
function requestCategory(facts: CardFacts): string {
  if (facts.kind === "network") return "new-site";
  if (facts.kind === "tool") return facts.toolRow?.category ?? "uses-tool";
  if (facts.kind === "escalate") return "outside-sandbox";
  const write = facts.capability === "write";
  const paths = facts.paths ?? [];
  if (paths.some((item) => item.zone === "sensitive")) return write ? "sensitive-write" : "sensitive-read";
  if (paths.some((item) => item.guard === "self")) return "cypher-data";
  if (paths.some((item) => item.guard === "protected")) return "runs-later";
  return write ? "outside-write" : "outside-read";
}

function known(category: string | undefined): string | undefined {
  return category !== undefined && category in CATEGORIES ? category : undefined;
}

/** The card's category (§4.2), and the one its facts are about (rule 3's concern never gives a fact). */
export function categoriesOf(facts: CardFacts): { shown: string; fact: string } {
  const floor = known(FLOOR_CATEGORIES[facts.floor?.id ?? ""]);
  const finding = known(facts.finding?.category);
  const concern = known(CONCERN_CATEGORIES[facts.review?.concern ?? ""]);
  const request = requestCategory(facts);
  return { shown: floor ?? finding ?? concern ?? request, fact: floor ?? finding ?? request };
}

// --- Segments -------------------------------------------------------------------------

const t = (text: string): Segment => ({ text });
const c = (text: string): Segment => ({ text, code: true });
const l = (text: string): Segment => ({ text, label: true });

/** Adjacent plain segments joined, empty ones dropped. */
function merged(list: readonly Segment[]): Segment[] {
  const out: Segment[] = [];
  for (const segment of list) {
    if (!segment.text) continue;
    const last = out.at(-1);
    const plain = (item: Segment) => !item.code && !item.label && !item.mark;
    if (last && plain(last) && plain(segment)) last.text += segment.text;
    else out.push({ ...segment });
  }
  return out;
}

/** A template's `{name}` slots filled: a slot whose value is code becomes a code segment; backticks mark code too. */
function fill(template: string, slots: Readonly<Record<string, Slot>>): Segment[] {
  const out: Segment[] = [];
  template.split("`").forEach((part, at) => {
    if (at % 2 === 1) {
      out.push(c(part));
      return;
    }
    for (const piece of part.split(/(\{\w+\})/)) {
      const key = /^\{(\w+)\}$/.exec(piece)?.[1];
      if (key === undefined) out.push(t(piece));
      else {
        const slot = slots[key];
        if (slot === undefined) out.push(t(piece));
        else if (typeof slot === "string") out.push(t(slot));
        else out.push(...slot);
      }
    }
  });
  return merged(out);
}

type Slot = string | Segment[];

/** At most `max` characters, the last an ellipsis. */
export function capped(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max - 1).join("")}…` : text;
}

// --- Places (a path's location class) ---------------------------------------------------

/**
 * Where a path is, by its `~` form, first row that matches. `in` reads in a title ("Create file in …"),
 * the label in the Target field. A path the ask site marks `project` is in the project; a path no row
 * names is outside it. Agent scratch rows name the agent whose scratch it is.
 */
export const PLACES: readonly { id: string; globs: readonly string[]; label: Words; in: Words }[] = [
  {
    id: "agent-scratch",
    globs: ["~/.gemini/antigravity-cli/brain/**", "~/.gemini/antigravity/brain/**"],
    label: { en: "Antigravity scratch folder", zh: "Antigravity 临时目录" },
    in: { en: "in Antigravity scratch folder", zh: "在 Antigravity 临时目录中" },
  },
  {
    id: "agent-scratch",
    globs: ["/private/tmp/claude-*/**", "/tmp/claude-*/**"],
    label: { en: "Claude Code scratch folder", zh: "Claude Code 临时目录" },
    in: { en: "in Claude Code scratch folder", zh: "在 Claude Code 临时目录中" },
  },
  {
    id: "temporary",
    globs: ["/tmp/**", "/private/tmp/**", "/var/folders/**", "/private/var/folders/**"],
    label: { en: "temporary folder", zh: "临时目录" },
    in: { en: "in temporary folder", zh: "在临时目录中" },
  },
  {
    id: "worktree",
    globs: ["~/.cypher/worktrees/**", "**/.worktrees/**", "**/worktrees/**"],
    label: { en: "another worktree", zh: "其他 worktree" },
    in: { en: "in another worktree", zh: "在其他 worktree 中" },
  },
];

const PROJECT_PLACE = { id: "project", label: { en: "in project", zh: "项目内" }, in: { en: "in project", zh: "在项目中" } } as const;
const OUTSIDE_PLACE = { id: "outside", label: { en: "outside project", zh: "项目外" }, in: { en: "outside project", zh: "在项目外" } } as const;
const MIXED_PLACE = { id: "mixed", label: { en: "several locations", zh: "多个位置" }, in: { en: "in several locations", zh: "在多个位置" } } as const;

type Place = { id: string; label: Words; in: Words };

const PLACE_PATTERNS = PLACES.map((row) => ({ row, patterns: row.globs.map((glob) => globToRegExp(glob, false)) }));

/** A path's place: the ask site's `project`, else the first `PLACES` row, else outside the project. */
export function placeOf(value: string, place?: string): Place {
  if (place === "project") return PROJECT_PLACE;
  const row = PLACE_PATTERNS.find((item) => item.patterns.some((pattern) => pattern.test(value)));
  return row?.row ?? OUTSIDE_PLACE;
}

/** The one place of several paths, or "several locations". */
function commonPlace(places: readonly Place[]): Place {
  const first = places[0] ?? OUTSIDE_PLACE;
  return places.every((place) => place.label.en === first.label.en) ? first : MIXED_PLACE;
}

// --- What the request does: action kinds ------------------------------------------------

/** Folder names that hold build output: deleting them loses nothing the next build doesn't make again. */
const BUILD_OUTPUT: ReadonlySet<string> = new Set(["target", "node_modules", "dist", "build", ".build", "DerivedData", ".next", "__pycache__", ".gradle", "out"]);

/** The last path component (a folder's without its slash). */
/**
 * A tool's wire name as the transcript names a call no catalogue row has (permission-runtime-gaps item 5): the TS twin of
 * crates/proto/src/view/tool_catalogue.rs `split_tool_name` + `humanize_tool_name`, pinned by the `fallback` cases of
 * protocol/vectors/tool-display-v1.json. Cypher's own prefixes (`mcp__cypher__`, `mcp_cypher_`) are dropped;
 * `mcp__<server>__<tool>` keeps its server; any other `mcp_` prefix is dropped whole.
 */
export function toolLabel(name: string): { label: string; server?: string } {
  let rest = name;
  let server: string | undefined;
  const own = ["mcp__cypher__", "mcp_cypher-antigravity_cypher_", "mcp_cypher_"].find((prefix) => name.startsWith(prefix) && name.length > prefix.length);
  if (own) rest = name.slice(own.length);
  else if (name.startsWith("mcp__")) {
    const tail = name.slice(5);
    const at = tail.indexOf("__");
    if (at > 0 && at + 2 < tail.length) {
      server = tail.slice(0, at);
      rest = tail.slice(at + 2);
    } else rest = tail;
  } else if (name.startsWith("mcp_") && name.length > 4) rest = name.slice(4);
  const words: string[] = [];
  for (const chunk of rest.split(/[^\p{L}\p{N}]/u)) {
    const chars = [...chunk];
    let word = "";
    chars.forEach((char, index) => {
      if (index > 0 && /\p{Lu}/u.test(char)) {
        const before = chars[index - 1];
        const nextLower = index + 1 < chars.length && /\p{Ll}/u.test(chars[index + 1]);
        if (/\p{Ll}|\p{N}/u.test(before) || (/\p{Lu}/u.test(before) && nextLower)) {
          words.push(word);
          word = "";
        }
      }
      word += char;
    });
    if (word) words.push(word);
  }
  const text = words.filter(Boolean).map((word) => word.toLowerCase()).join(" ");
  const label = text ? text[0].toUpperCase() + text.slice(1) : "Tool";
  return { label, ...(server ? { server } : {}) };
}

/** A tool as the card names it in a line: its label, with its MCP server ("Publish files (claude-artifacts)"). */
export function toolShown(name: string): string {
  const { label, server } = toolLabel(name);
  return server ? `${label} (${server})` : label;
}

function baseName(value: string): string {
  const parts = value.replace(/\/+$/, "").split("/");
  return parts.at(-1) || value;
}

interface PathInfo {
  value: string;
  name: string;
  isDir?: boolean;
  place: Place;
  size?: number;
}

/** What the action rows read. */
interface Ctx {
  facts: Facts;
  category: string;
  paths: PathInfo[];
  deleted: PathInfo[];
  branch?: CardTarget;
  remoteDelete?: CardTarget;
  grades: string[];
  command?: CommandRow & { program: string };
}

type Facts = CardFacts & { targets: CardTarget[] };

/** Package and fetch commands a line's first acting command may be (program and subcommand), as data. */
interface CommandRow {
  match: RegExp;
  title: Words;
  effect: Words;
  undo: Undo;
}

const COMMAND_ROWS: readonly CommandRow[] = [
  {
    match: /^(npm|pnpm|yarn|bun)\s+(install|i|ci|add)\b/,
    title: { en: "Install {program} dependencies (network access)", zh: "安装 {program} 依赖（需网络访问）" },
    effect: { en: "Downloads packages and updates the project's dependency folder and lock file", zh: "下载软件包，并更新项目的依赖目录和锁文件" },
    undo: { level: "recoverable", how: { en: "remove the installed packages and restore the lock file", zh: "删除已安装的软件包并恢复锁文件" } },
  },
  {
    match: /^(pip3?|uv|poetry|pipenv)\s+(install|sync|add)\b/,
    title: { en: "Install Python packages (network access)", zh: "安装 Python 软件包（需网络访问）" },
    effect: { en: "Downloads packages into the active Python environment", zh: "下载软件包到当前 Python 环境" },
    undo: { level: "recoverable", how: { en: "uninstall the packages", zh: "卸载这些软件包" } },
  },
  {
    match: /^(cargo)\s+(fetch|install|update|add)\b/,
    title: { en: "Fetch Rust crates (network access)", zh: "获取 Rust crate（需网络访问）" },
    effect: { en: "Downloads crates and may update Cargo.lock", zh: "下载 crate，可能更新 Cargo.lock" },
    undo: { level: "recoverable", how: { en: "restore Cargo.lock", zh: "恢复 Cargo.lock" } },
  },
  {
    match: /^(brew)\s+(install|upgrade|reinstall)\b/,
    title: { en: "Install Homebrew packages (network access)", zh: "安装 Homebrew 软件包（需网络访问）" },
    effect: { en: "Installs software for every user of this machine", zh: "为本机所有用户安装软件" },
    undo: { level: "recoverable", how: { en: "brew uninstall", zh: "brew uninstall" } },
  },
  {
    match: /^(git)\s+(clone|fetch|pull)\b/,
    title: { en: "Fetch from a Git remote (network access)", zh: "从 Git 远程获取（需网络访问）" },
    effect: { en: "Downloads commits; pull also merges them into the current branch", zh: "下载提交；pull 还会将其合并到当前分支" },
    undo: { level: "recoverable", how: { en: "reset the branch to its previous commit", zh: "将分支重置到之前的提交" } },
  },
];

/** How a change can be undone: the level is the field's first words, `how` goes in brackets. */
interface Undo {
  level: "reversible" | "recoverable" | "irreversible" | "none" | "depends";
  how?: Words;
}

const UNDO_LEVELS: Readonly<Record<Undo["level"], Words>> = {
  reversible: { en: "Reversible", zh: "可撤销" },
  recoverable: { en: "Recoverable", zh: "可恢复" },
  irreversible: { en: "Not reversible", zh: "不可撤销" },
  none: { en: "Not applicable", zh: "不适用" },
  depends: { en: "Depends on the command", zh: "取决于命令" },
};

/**
 * Each action kind's title, effect and reversibility, en and zh: the first row whose `when` holds. Templates
 * fill `{slots}` from `slots(x)`; a slot holding segments (a name in the code face) stays code. `header`
 * overrides the category's label where the action names it better (a push reads "Publish").
 */
interface ActionRow {
  id: string;
  when: (x: Ctx) => boolean;
  header?: Words;
  title: Words | ((x: Ctx) => Words);
  effect: Words | ((x: Ctx) => Words);
  undo: Undo | ((x: Ctx) => Undo);
  slots?: (x: Ctx, lang: Lang) => Record<string, Slot>;
}

const PUBLISH: Words = { en: "Publish", zh: "发布" };
const IRRECALLABLE: Undo = { level: "irreversible", how: { en: "data sent cannot be recalled", zh: "已发送的数据无法收回" } };
const READ_ONLY: Undo = { level: "none", how: { en: "read only; nothing on disk changes", zh: "只读，不改动磁盘" } };

function pushSlots(x: Ctx): Record<string, Slot> {
  const branch = x.branch!;
  return { branch: [c(branch.value)], remote: branch.remote ?? "the remote" };
}

/** The deleted paths as an object phrase: one name, n same-named folders, n build-output folders, n items. */
function deletedObject(x: Ctx, lang: Lang): Segment[] {
  const list = x.deleted;
  const first = list[0];
  const dirs = list.every((item) => item.isDir === true);
  const files = list.every((item) => item.isDir === false);
  if (list.length === 1) {
    if (dirs && BUILD_OUTPUT.has(first.name)) return lang === "en" ? [t("build output "), c(`${first.name}/`)] : [t("编译产物 "), c(`${first.name}/`)];
    const noun = dirs ? { en: "folder ", zh: "文件夹 " } : files ? { en: "file ", zh: "文件 " } : { en: "", zh: "" };
    return [t(noun[lang]), c(dirs ? `${first.name}/` : first.name)];
  }
  const sameName = list.every((item) => item.name === first.name);
  if (sameName && BUILD_OUTPUT.has(first.name)) {
    const holders = commonPlace(list.map((item) => item.place)).id === "worktree" ? { en: "worktrees", zh: "个 worktree " } : { en: "folders", zh: "个文件夹" };
    return lang === "en" ? [t(`build output of ${list.length} ${holders.en}`)] : [t(`${list.length} ${holders.zh}的编译产物`)];
  }
  if (sameName) return lang === "en" ? [t(`${list.length} `), c(`${first.name}${dirs ? "/" : ""}`), t(dirs ? " folders" : " items")] : [t(`${list.length} 个 `), c(`${first.name}${dirs ? "/" : ""}`), t(dirs ? " 文件夹" : " 项")];
  const noun = dirs ? { en: "folders", zh: "个文件夹" } : files ? { en: "files", zh: "个文件" } : { en: "items", zh: "项" };
  return [t(lang === "en" ? `${list.length} ${noun.en}` : `${list.length} ${noun.zh}`)];
}

/** What a file tool does to its path, by tool (else by capability). */
const FILE_VERBS: Readonly<Record<string, { file: Words; folder: Words }>> = {
  read: { file: { en: "Read file", zh: "读取文件" }, folder: { en: "Read folder", zh: "读取文件夹" } },
  ls: { file: { en: "List", zh: "列出" }, folder: { en: "List folder", zh: "列出文件夹" } },
  find: { file: { en: "Search", zh: "查找" }, folder: { en: "Search folder", zh: "查找文件夹" } },
  grep: { file: { en: "Search file", zh: "搜索文件" }, folder: { en: "Search folder", zh: "搜索文件夹" } },
  request_permission: { file: { en: "Access", zh: "访问" }, folder: { en: "Access folder", zh: "访问文件夹" } },
};

function readVerb(x: Ctx): Words {
  const row = FILE_VERBS[x.facts.tool] ?? FILE_VERBS.read;
  return x.paths[0]?.isDir === true ? row.folder : row.file;
}

/** The object of a file request: the first path's name, with "and N more". */
function pathObject(x: Ctx, lang: Lang): Segment[] {
  const first = x.paths[0];
  if (!first) return [];
  const more = x.paths.length - 1;
  return [c(first.isDir ? `${first.name}/` : first.name), t(more > 0 ? (lang === "en" ? ` and ${more} more` : ` 等 ${x.paths.length} 项`) : "")];
}

const writes = (x: Ctx) => x.facts.kind === "access" && x.facts.capability === "write";
const sensitive = (x: Ctx) => (x.facts.paths ?? []).some((item) => item.zone === "sensitive");

export const ACTIONS: readonly ActionRow[] = [
  {
    id: "send-secret",
    when: (x) => x.facts.secret !== undefined,
    title: (x) =>
      x.facts.secret!.host
        ? { en: "Send credentials file {secret} to {host}", zh: "将凭据文件 {secret} 发送至 {host}" }
        : { en: "Send credentials file {secret} off this machine", zh: "将凭据文件 {secret} 发送出本机" },
    effect: (x) =>
      x.facts.secret!.host
        ? { en: "The contents of {secret} reach {host}", zh: "{secret} 的内容将到达 {host}" }
        : { en: "The contents of {secret} leave this machine through {sink}", zh: "{secret} 的内容将经由 {sink} 离开本机" },
    undo: IRRECALLABLE,
    slots: (x) => ({ secret: [c(x.facts.secret!.name)], host: x.facts.secret!.host ?? "", sink: [c(x.facts.secret!.sink ?? "")] }),
  },
  {
    id: "delete-remote-branch",
    when: (x) => x.remoteDelete !== undefined,
    title: { en: "Delete remote branch {branch} on {remote}", zh: "删除 {remote} 上的远程分支 {branch}" },
    effect: { en: "Removes the branch for everyone who uses {remote}", zh: "所有使用 {remote} 的人都将失去该分支" },
    undo: { level: "recoverable", how: { en: "push the branch again from a local copy", zh: "从本地副本重新推送该分支" } },
    slots: (x) => ({ branch: [c(x.remoteDelete!.value)], remote: x.remoteDelete!.remote ?? "the remote" }),
  },
  {
    id: "force-push",
    when: (x) => x.branch !== undefined && x.grades.includes("force-push"),
    header: PUBLISH,
    title: { en: "Force-push to {remote} {branch} branch", zh: "强制推送至 {remote} 的 {branch} 分支" },
    effect: { en: "Replaces {branch} on {remote}; commits missing from this push are dropped from it", zh: "替换 {remote} 上的 {branch}；本次推送中没有的提交将从该分支移除" },
    undo: { level: "irreversible", how: { en: "overwritten commits may be lost", zh: "被覆盖的提交可能丢失" } },
    slots: (x) => pushSlots(x),
  },
  {
    id: "push-default",
    when: (x) => x.branch !== undefined && (x.grades.includes("push-default") || /^(main|master)$/.test(x.branch.value)),
    header: PUBLISH,
    title: { en: "Push commits to {remote} {branch} branch", zh: "推送提交至 {remote} 的 {branch} 分支" },
    effect: { en: "Updates {branch} on {remote} for everyone with access; may start CI or a deployment", zh: "为所有有权限的人更新 {remote} 上的 {branch}；可能触发 CI 或部署" },
    undo: { level: "recoverable", how: { en: "revert with a new commit", zh: "通过新的提交回退" } },
    slots: (x) => pushSlots(x),
  },
  {
    id: "push-branch",
    when: (x) => x.branch !== undefined,
    header: PUBLISH,
    title: { en: "Push commits to {remote} {branch} branch", zh: "推送提交至 {remote} 的 {branch} 分支" },
    effect: { en: "Updates {branch} on {remote}, visible to everyone with access", zh: "更新 {remote} 上的 {branch}，所有有权限的人可见" },
    undo: { level: "reversible", how: { en: "delete or reset the remote branch", zh: "删除或重置该远程分支" } },
    slots: (x) => pushSlots(x),
  },
  {
    id: "tag",
    when: (x) => x.grades.includes("tag") || x.facts.targets.some((target) => target.kind === "tag" && target.action === "push"),
    header: PUBLISH,
    title: { en: "Push tag {tag}", zh: "推送标签 {tag}" },
    effect: { en: "Publishes the tag; a release workflow may start from it", zh: "发布该标签；可能由此触发发布流程" },
    undo: { level: "irreversible", how: { en: "anything it started has run", zh: "已触发的流程无法撤回" } },
    slots: (x) => ({ tag: [c(x.facts.targets.find((target) => target.kind === "tag")?.value ?? "")] }),
  },
  {
    id: "release",
    when: (x) => x.grades.includes("release") || x.grades.includes("deploy"),
    header: PUBLISH,
    title: (x) => (x.grades.includes("release") ? { en: "Publish a release", zh: "发布版本" } : { en: "Deploy", zh: "部署" }),
    effect: { en: "Makes this version available to its users", zh: "向用户提供此版本" },
    undo: (x) => (x.grades.includes("release") ? { level: "irreversible", how: { en: "a published version stays published", zh: "已发布的版本无法收回" } } : { level: "recoverable", how: { en: "deploy the previous version", zh: "重新部署上一版本" } }),
  },
  {
    id: "delete-paths",
    when: (x) => x.deleted.length > 0,
    title: { en: "Delete {object}", zh: "删除{object}" },
    effect: (x) =>
      x.deleted.every((item) => BUILD_OUTPUT.has(item.name))
        ? { en: "Removes build output from disk; the next build makes it again", zh: "从磁盘删除编译产物；下次编译时会重新生成" }
        : x.deleted.length === 1
          ? { en: "Removes it from disk", zh: "从磁盘删除" }
          : { en: "Removes {count} items from disk", zh: "从磁盘删除 {count} 项" },
    undo: (x) =>
      x.deleted.every((item) => BUILD_OUTPUT.has(item.name))
        ? { level: "recoverable", how: { en: "the next build makes it again", zh: "下次编译会重新生成" } }
        : x.facts.undoable === true
          ? { level: "recoverable" }
          : { level: "irreversible", how: { en: "no copy is kept", zh: "不保留副本" } },
    // Chinese runs the verb into its object, with a space only before a number or a name in the code face.
    slots: (x, lang) => {
      const object = deletedObject(x, lang);
      const spaced = lang === "zh" && (object[0]?.code === true || /^\d/.test(object[0]?.text ?? ""));
      return { object: spaced ? [t(" "), ...object] : object, count: String(x.deleted.length) };
    },
  },
  {
    id: "permission-system",
    when: (x) => x.category === "permission-system",
    title: { en: "Change permission settings file {name}", zh: "修改权限设置文件 {name}" },
    effect: { en: "Changes what agents may do without asking", zh: "改变 agent 无需询问即可执行的操作" },
    undo: { level: "reversible", how: { en: "restore the previous file", zh: "恢复原文件" } },
    slots: (x) => ({ name: [c(x.facts.targets.find((target) => target.mark === "permission-system")?.value.split("/").at(-1) ?? x.paths[0]?.name ?? "")] }),
  },
  {
    id: "read-sensitive",
    when: (x) => x.facts.kind === "access" && !writes(x) && sensitive(x),
    title: (x) => (x.paths[0]?.isDir === true ? { en: `${readVerb(x).en} {object} (sensitive)`, zh: `${readVerb(x).zh} {object}（敏感）` } : { en: "Read credentials file {object}", zh: "读取凭据文件 {object}" }),
    effect: { en: "The contents are sent to the model provider", zh: "内容将发送给模型服务商" },
    undo: { level: "irreversible", how: { en: "the contents leave this machine once read", zh: "内容一经读取即离开本机" } },
    slots: (x, lang) => ({ object: pathObject(x, lang) }),
  },
  {
    id: "write-sensitive",
    when: (x) => writes(x) && sensitive(x),
    title: { en: "Write credentials file {object}", zh: "写入凭据文件 {object}" },
    effect: { en: "Changes the stored credentials", zh: "改变已保存的凭据" },
    undo: { level: "irreversible", how: { en: "the previous contents are replaced", zh: "原内容将被替换" } },
    slots: (x, lang) => ({ object: pathObject(x, lang) }),
  },
  {
    id: "create-file",
    when: (x) => writes(x) && x.paths.length > 0 && (x.facts.paths ?? []).every((item) => item.exists === false),
    title: { en: "Create file {place}", zh: "{place}创建文件" },
    effect: { en: "Adds a new file {object}", zh: "新增文件 {object}" },
    undo: { level: "reversible", how: { en: "delete the new file", zh: "删除新文件" } },
    slots: (x, lang) => ({ place: commonPlace(x.paths.map((item) => item.place)).in[lang], object: pathObject(x, lang) }),
  },
  {
    id: "modify-file",
    when: (x) => writes(x),
    title: { en: "Modify file {object} {place}", zh: "{place}修改文件 {object}" },
    effect: (x) => (x.facts.diff ? { en: "Changes the file as shown in Details", zh: "按详情中所示修改该文件" } : { en: "Replaces the file's contents", zh: "替换该文件的内容" }),
    undo: (x) => (x.facts.diff ? { level: "reversible", how: { en: "apply the change in Details in reverse", zh: "反向应用详情中的改动" } } : { level: "irreversible", how: { en: "the previous contents are not kept", zh: "不保留原内容" } }),
    slots: (x, lang) => ({ place: commonPlace(x.paths.map((item) => item.place)).in[lang], object: pathObject(x, lang) }),
  },
  {
    id: "read-outside",
    when: (x) => x.facts.kind === "access",
    title: (x) => ({ en: `${readVerb(x).en} {object} {place}`, zh: `{place}${readVerb(x).zh} {object}` }),
    effect: { en: "The contents are sent to the model provider", zh: "内容将发送给模型服务商" },
    undo: READ_ONLY,
    slots: (x, lang) => ({ place: commonPlace(x.paths.map((item) => item.place)).in[lang], object: pathObject(x, lang) }),
  },
  {
    id: "reach-site",
    when: (x) => x.facts.kind === "network" && x.facts.domain !== undefined,
    title: { en: "Connect to {domain}", zh: "连接 {domain}" },
    effect: { en: "Commands may send data to and receive data from {domain}", zh: "命令可向 {domain} 发送和接收数据" },
    undo: { level: "none", how: { en: "nothing on this machine changes", zh: "不改动本机" } },
    slots: (x) => ({ domain: x.facts.domain! }),
  },
  {
    id: "tool",
    when: (x) => x.facts.kind === "tool",
    title: (x) => ({ en: x.facts.toolRow?.en ?? TOOL_DEFAULT.en, zh: x.facts.toolRow?.zh ?? TOOL_DEFAULT.zh }),
    effect: (x) => x.facts.toolRow?.effect ?? TOOL_DEFAULT.effect,
    undo: (x) => x.facts.toolRow?.undo ?? TOOL_DEFAULT.undo,
    slots: (x) => ({ tool: [c(x.facts.tool)] }),
  },
  {
    id: "package-command",
    when: (x) => x.command !== undefined,
    title: (x) => x.command!.title,
    effect: (x) => x.command!.effect,
    undo: (x) => x.command!.undo,
    slots: (x) => ({ program: x.command!.program }),
  },
  {
    id: "run-command",
    when: () => true,
    title: { en: "Run {program} outside the sandbox", zh: "在沙盒外运行 {program}" },
    effect: { en: "Runs with your account's files, keys and network", zh: "以你的账户运行，可访问你的文件、密钥和网络" },
    undo: { level: "depends", how: { en: "see Details", zh: "见详情" } },
    slots: (x) => ({ program: [c(programOf(x.facts) ?? x.facts.tool)] }),
  },
];

const DIRECTORY_MOVES: ReadonlySet<string> = new Set(["cd", "pushd", "popd"]);

/** The parsed line's commands that do something (directory moves left out). */
function acting(facts: CardFacts): string[] {
  return (facts.commands ?? []).filter((text) => !DIRECTORY_MOVES.has(text.trim().split(/\s+/)[0] ?? ""));
}

/** A command's short name: its program, and its subcommand when the next word is one (no options, no paths). */
function programOf(facts: CardFacts): string | undefined {
  const first = acting(facts)[0] ?? facts.command;
  if (!first) return undefined;
  const words = first.trim().split(/\s+/).filter((word) => !/^[A-Z_][A-Z0-9_]*=/.test(word));
  const program = (words[0] ?? "").split("/").at(-1) ?? "";
  const sub = words[1];
  return capped(sub && /^[a-z][a-z0-9-]*$/.test(sub) ? `${program} ${sub}` : program, 40);
}

/** Where the line's acting command runs: the last literal `cd` before it, else the request's cwd. */
function workDir(facts: CardFacts): string | undefined {
  let dir = facts.cwd;
  for (const text of facts.commands ?? []) {
    const words = text.trim().split(/\s+/);
    if (!DIRECTORY_MOVES.has(words[0] ?? "")) break;
    const to = words[1];
    if (words[0] === "cd" && to && to !== "-" && !/[$`*?]/.test(to)) dir = to.replace(/^["']|["']$/g, "");
  }
  return dir;
}

function commandRow(facts: CardFacts): (CommandRow & { program: string }) | undefined {
  if (facts.kind !== "escalate") return undefined;
  for (const text of acting(facts)) {
    const words = text.trim().split(/\s+/).filter((word) => !/^[A-Z_][A-Z0-9_]*=/.test(word)).join(" ");
    const row = COMMAND_ROWS.find((item) => item.match.test(words));
    if (row) return { ...row, program: words.split(/\s+/)[0] };
  }
  return undefined;
}

// --- The fixed fields ---------------------------------------------------------------------

const FIELD_LABELS = {
  requester: { en: "Requested by: ", zh: "请求方：" },
  target: { en: "Target: ", zh: "对象：" },
  purpose: { en: "Purpose: ", zh: "用途：" },
  effect: { en: "Effect: ", zh: "影响：" },
  undo: { en: "Reversibility: ", zh: "可撤销性：" },
  required: { en: "Approval required: ", zh: "需确认原因：" },
  cwd: { en: "Working directory: ", zh: "工作目录：" },
  lasting: { en: "Lasting approval: ", zh: "持续授权：" },
  note: { en: "Reviewer note: ", zh: "审核模型意见：" },
} as const;

const HEADING: Words = { en: "Permission request", zh: "权限请求" };
const DETAILS: Words = { en: "Details", zh: "详情" };
const BODY_LABELS: Readonly<Record<CardFacts["kind"], Words>> = {
  escalate: { en: "Command", zh: "命令" },
  network: { en: "Command", zh: "命令" },
  access: { en: "Path", zh: "路径" },
  tool: { en: "Input", zh: "输入" },
};

const REQUESTER_FALLBACK: Words = { en: "Agent in this chat", zh: "本聊天中的 agent" };

/** The purpose's source tags. */
const PURPOSE_SOURCES = {
  agent: { en: "stated by the agent", zh: "agent 说明" },
  owner: { en: "from your request", zh: "依据你的请求" },
  step: { en: "current step", zh: "当前步骤" },
} as const;
const NOT_STATED: Words = { en: "Not stated", zh: "未说明" };

const QUOTE_MAX = 80;

function purposeField(facts: CardFacts, purpose: string | undefined, lang: Lang): Segment[] {
  const tagged = (text: string, source: Words) => [t(text), l(lang === "en" ? ` (${source.en})` : `（${source.zh}）`)];
  if (purpose) {
    const reason = facts.reason?.trim();
    return tagged(reason ? joinPurpose(purpose, reason, lang) : purpose, PURPOSE_SOURCES.agent);
  }
  const consent = facts.owner?.consent;
  if (consent?.quote.trim()) return tagged(lang === "en" ? `“${capped(consent.quote.trim().split("\n")[0], QUOTE_MAX)}”` : `「${capped(consent.quote.trim().split("\n")[0], QUOTE_MAX)}」`, PURPOSE_SOURCES.owner);
  if (facts.step?.trim()) return tagged(capped(facts.step.trim(), PURPOSE_MAX), PURPOSE_SOURCES.step);
  return [t(NOT_STATED[lang])];
}

/**
 * The agent's label and its reason as one purpose. A reason that is a sentence of its own (it
 * starts with a capital: "The user asked…") follows the label as a sentence, not after "; ",
 * which would read "…origin; The user asked…".
 */
function joinPurpose(purpose: string, reason: string, lang: Lang): string {
  if (lang !== "en") return `${purpose}；${reason}`;
  if (!/^\p{Lu}/u.test(reason)) return `${purpose}; ${reason}`;
  return `${purpose}${/[.!?]$/.test(purpose) ? "" : "."} ${reason}`;
}

/** A size in the largest unit that keeps it at least 1 ("about 37 GB"). */
function sizeText(bytes: number, lang: Lang): string {
  const units = ["bytes", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  const shown = value >= 10 || unit === 0 ? Math.round(value).toString() : value.toFixed(1);
  return lang === "en" ? `about ${shown} ${units[unit]}` : `约 ${shown} ${units[unit]}`;
}

function targetField(x: Ctx, lang: Lang): Segment[] {
  const { facts } = x;
  const sep = t(" · ");
  if (facts.secret) {
    const file = x.paths[0];
    const where = file ? [sep, t(file.place.label[lang])] : [];
    const host = facts.secret.host ? [t(lang === "en" ? `; destination ${facts.secret.host}` : `；目标 ${facts.secret.host}`)] : [];
    return [c(facts.secret.name), ...where, ...host];
  }
  const branch = x.remoteDelete ?? x.branch;
  if (branch) {
    const commits = branch.commits !== undefined ? (lang === "en" ? ` (${branch.commits} commit${branch.commits === 1 ? "" : "s"})` : `（${branch.commits} 个提交）`) : "";
    const remote = branch.remote ?? (lang === "en" ? "remote" : "远程");
    return lang === "en" ? [c(`${remote}/${branch.value}`), t(`${commits} · remote branch`)] : [c(`${remote}/${branch.value}`), t(`${commits} · 远程分支`)];
  }
  const list = x.deleted.length ? x.deleted : x.paths;
  if (list.length) {
    const place = commonPlace(list.map((item) => item.place)).label[lang];
    const sizes = list.map((item) => item.size);
    const size = sizes.every((value) => value !== undefined) ? `${lang === "en" ? ", " : "，"}${sizeText(sizes.reduce<number>((sum, value) => sum + (value ?? 0), 0), lang)}` : "";
    if (list.length === 1) return [c(list[0].isDir ? `${list[0].name}/` : list[0].name), t(`${size}`), sep, t(place)];
    const first = list[0];
    const dirs = list.every((item) => item.isDir === true);
    if (list.every((item) => item.name === first.name))
      return lang === "en" ? [t(`${list.length} `), c(`${first.name}${dirs ? "/" : ""}`), t(`${dirs ? " folders" : " items"}${size}`), sep, t(place)] : [t(`${list.length} 个 `), c(`${first.name}${dirs ? "/" : ""}`), t(`${dirs ? " 文件夹" : " 项"}${size}`), sep, t(place)];
    return [t(lang === "en" ? `${list.length} ${dirs ? "folders" : "items"}${size}` : `${list.length} ${dirs ? "个文件夹" : "项"}${size}`), sep, t(place)];
  }
  const host = facts.targets.find((target) => target.kind === "host");
  if (facts.kind === "network" && facts.domain) return [c(facts.domain), sep, t(lang === "en" ? "network host" : "网络主机")];
  // The tool by the name the transcript gives it (`toolShown`: "Publish files (claude-artifacts)"), not its wire name.
  if (facts.kind === "tool") return host ? [c(host.value), sep, t(lang === "en" ? `via ${toolShown(facts.tool)}` : `经由 ${toolShown(facts.tool)}`)] : [c(facts.tool), sep, t(lang === "en" ? "external tool" : "外部工具")];
  if (host) return [c(host.value), sep, t(lang === "en" ? "network host" : "网络主机")];
  const program = programOf(facts) ?? facts.tool;
  const dir = workDir(facts);
  // A quick chat's scratch folder (or memory pass folder) is named by its internal id: say whose folder it is instead.
  if (dir && (isScratchFolder(dir) || isMemoryPassFolder(dir))) return [c(program), t(CHAT_FOLDER[lang])];
  // A workspace's bot folder is named by its bot id: say whose folder it is instead.
  if (dir && (isWorkspaceBotFolder(dir) || (facts.projectIsWorkspace && dir === facts.cwd))) {
    return [c(program), t(WORKSPACE_FOLDER[lang])];
  }
  const cwd = dir ? baseName(dir) : undefined;
  return cwd ? [c(program), t(lang === "en" ? ` in ${cwd}/` : `，位于 ${cwd}/`)] : [c(program)];
}

// --- The rule that made it ask ----------------------------------------------------------

/** By floor row (the floor holds it whatever the reviewing model would say). */
export const REQUIRED_FLOOR: Readonly<Record<string, Words>> = {
  "secret-off-machine": { en: "A credentials file would leave this machine; this is never approved automatically.", zh: "凭据文件将离开本机；此类请求从不自动批准。" },
  "permission-system": { en: "Changes to the permission system are never approved automatically.", zh: "对权限系统的修改从不自动批准。" },
  "owner-rule": { en: "A rule you set requires confirmation for this kind of request.", zh: "你设置的规则要求此类请求须经确认。" },
  "owner-denied": { en: "A similar request was denied earlier in this chat.", zh: "本聊天中此前已拒绝过类似请求。" },
  "other-task": { en: "It affects another chat's or task's resources; this is never approved automatically.", zh: "涉及其他聊天或任务的资源；此类请求从不自动批准。" },
};

/** By how the review went, `state:cause` first (fixes 2026-12 item 3: a broken reviewer is named as such). */
export const REQUIRED_REVIEW: Readonly<Record<string, Words>> = {
  unavailable: { en: "Automatic review unavailable (the reviewing model gave no decision).", zh: "自动审核不可用（审核模型未给出结论）。" },
  "unavailable:none": { en: "Automatic review unavailable (no working reviewing model is configured).", zh: "自动审核不可用（未配置可用的审核模型）。" },
  "unavailable:auth": { en: "Automatic review unavailable (the reviewing model cannot sign in or is out of quota).", zh: "自动审核不可用（审核模型无法登录或额度已用尽）。" },
  "unavailable:timeout": { en: "Automatic review unavailable (the reviewing model did not respond in time).", zh: "自动审核不可用（审核模型未在时限内响应）。" },
  "unavailable:error": { en: "Automatic review unavailable (the reviewing model returned an error).", zh: "自动审核不可用（审核模型返回错误）。" },
  "unavailable:unreadable": { en: "Automatic review unavailable (the reviewing model's answer could not be read).", zh: "自动审核不可用（无法解析审核模型的回答）。" },
  paused: { en: "Automatic review is paused.", zh: "自动审核已暂停。" },
};

/** The causes `REQUIRED_REVIEW` has a row for: what a producer may put in `review.cause`. */
export const REVIEW_CAUSES = ["none", "auth", "timeout", "error", "unreadable"] as const;

/** By the concern the reviewing model asked with (judge.ts `CONCERN_TABLE`). */
export const REQUIRED_CONCERN: Readonly<Record<Concern, Words>> = {
  retracted: { en: "you withdrew or postponed this request", zh: "你已撤回或推迟此请求" },
  "other-target": { en: "its target differs from the one you named", zh: "其对象与你指定的不同" },
  "not-owner": { en: "the request does not come from you", zh: "该请求并非来自你" },
  "other-task": { en: "it affects another chat's or task's resources", zh: "涉及其他聊天或任务的资源" },
  "destroys-data": { en: "it deletes or overwrites data outside this task", zh: "会删除或覆盖本任务以外的数据" },
  "outside-audience": { en: "it publishes or sends something beyond this machine", zh: "会向本机以外发布或发送内容" },
  "installed-app": { en: "it reads the installed Cypher app's private data", zh: "会读取已安装 Cypher 的私有数据" },
  secret: { en: "it reads or uses a credentials file you did not mention", zh: "会读取或使用你未提及的凭据文件" },
  "opaque-code": { en: "it runs code Cypher cannot read", zh: "会运行 Cypher 无法解析的代码" },
  "system-change": { en: "it changes this machine beyond this task", zh: "会改动本任务以外的系统设置" },
};

const FLAGGED: Words = { en: "The reviewing model flagged it: ", zh: "审核模型指出：" };
const ASKED: Words = { en: "The reviewing model asked for confirmation.", zh: "审核模型要求确认。" };
const NO_RULE: Words = { en: "No rule allows this request automatically.", zh: "没有规则自动允许此请求。" };

function requiredText(facts: CardFacts, lang: Lang): string {
  const floor = REQUIRED_FLOOR[facts.floor?.id ?? ""];
  if (floor) return floor[lang];
  const state = facts.review?.state ?? "";
  const review = REQUIRED_REVIEW[`${state}:${facts.review?.cause ?? ""}`] ?? REQUIRED_REVIEW[state];
  if (review) return review[lang];
  if (state === "asked") {
    const concern = facts.review?.concern;
    const row = concern && (CONCERNS as readonly string[]).includes(concern) ? REQUIRED_CONCERN[concern as Concern] : undefined;
    return row ? `${FLAGGED[lang]}${row[lang]}${lang === "en" ? "." : "。"}` : ASKED[lang];
  }
  return NO_RULE[lang];
}

// --- Details --------------------------------------------------------------------------------

/** What the lasting option would allow, by scope: the words after the pattern. */
const SCOPES: Readonly<Record<CardLasting["scope"], Words>> = {
  project: { en: "in this project", zh: "在本项目内" },
  task: { en: "until your next message", zh: "在你发出下一条消息之前" },
  chat: { en: "in this chat", zh: "在本聊天中" },
  always: { en: "everywhere, from now on", zh: "此后在所有位置" },
};

/** A `project` scope when the project is a quick chat's scratch folder (`projectIsChat`). */
const CHAT_PROJECT: Words = { en: "in this chat", zh: "在本聊天内" };

/** A `project` scope when the project is a workspace's bot folder (`projectIsWorkspace`). */
const WORKSPACE_PROJECT: Words = { en: "in this workspace", zh: "在本工作区内" };

/** Where a bare command runs when that is a quick chat's scratch folder (the Target field). */
const CHAT_FOLDER: Words = { en: " in this chat's folder", zh: "，位于本聊天的文件夹" };

/** Where a bare command runs when that is a workspace's bot folder (the Target field). */
const WORKSPACE_FOLDER: Words = { en: " in this workspace's folder", zh: "，位于本工作区的文件夹" };

const NOT_OFFERED: Words = { en: "Not offered", zh: "不提供" };
const EVERY_CALL: Words = { en: "Not offered (this request is confirmed every time)", zh: "不提供（此类请求每次都须确认）" };

function lastingRow(facts: CardFacts, lang: Lang): Segment[] {
  if (facts.asksEveryCall) return [t(EVERY_CALL[lang])];
  const lasting = facts.lasting;
  if (!lasting || lasting.patterns.length === 0) return [t(NOT_OFFERED[lang])];
  const more = lasting.patterns.length - 1;
  const extra = more > 0 ? (lang === "en" ? ` and ${more} more` : ` 等 ${lasting.patterns.length} 条`) : "";
  const scope =
    lasting.scope === "project"
      ? facts.projectIsChat
        ? CHAT_PROJECT
        : facts.projectIsWorkspace
          ? WORKSPACE_PROJECT
          : SCOPES.project
      : SCOPES[lasting.scope];
  return lang === "en"
    ? [t(`“${lasting.option}” allows `), c(capped(lasting.patterns[0], 60)), t(`${extra} ${scope.en}`)]
    : [t(`选择“${lasting.option}”将${scope.zh}允许 `), c(capped(lasting.patterns[0], 60)), t(extra)];
}

/** The language the owner writes in (§5.6): Chinese when their latest words have at least two Han characters and more than Latin words. */
export function cardLanguage(words: readonly { text: string }[] | undefined): Lang {
  const latest = words?.at(-1)?.text;
  if (!latest) return "en";
  const han = latest.match(/\p{Script=Han}/gu)?.length ?? 0;
  const latin = latest.match(/[A-Za-z]+/g)?.length ?? 0;
  return han >= 2 && han > latin ? "zh" : "en";
}

const BODY_MAX = 2000;
const CHANGE_MAX = 1200;

function bodyText(facts: CardFacts): string {
  let text: string;
  if (facts.kind === "access") text = (facts.paths ?? []).map((item) => item.path).join("\n");
  else if (facts.kind === "tool") {
    try {
      text = typeof facts.toolInput === "string" ? facts.toolInput : (JSON.stringify(facts.toolInput ?? {}, null, 2) ?? "");
    } catch {
      text = String(facts.toolInput);
    }
  } else text = facts.command ?? "";
  return capped(text, BODY_MAX);
}

/** The body as segments, each marked target's written form marked where it first occurs uncovered (§5.5). */
function marked(body: string, targets: readonly CardTarget[]): Segment[] {
  const spans: { start: number; end: number; mark: string }[] = [];
  for (const target of targets) {
    if (!target.mark) continue;
    const needle = target.written ?? target.value;
    if (!needle) continue;
    for (let at = body.indexOf(needle); at >= 0; at = body.indexOf(needle, at + 1)) {
      const end = at + needle.length;
      if (spans.some((span) => at < span.end && end > span.start)) continue;
      spans.push({ start: at, end, mark: target.mark });
      break;
    }
  }
  spans.sort((a, b) => a.start - b.start);
  const out: Segment[] = [];
  let at = 0;
  for (const span of spans) {
    if (span.start > at) out.push(t(body.slice(at, span.start)));
    out.push({ text: body.slice(span.start, span.end), mark: span.mark });
    at = span.end;
  }
  if (at < body.length) out.push(t(body.slice(at)));
  return out.length ? out : [t(body || " ")];
}

// --- The card -------------------------------------------------------------------------

const PURPOSE_MAX = 200;
const NOTE_MAX = 400;

/** What the action rows read, from the facts. */
function context(facts: Facts, category: string): Ctx {
  const fromPaths: PathInfo[] = (facts.paths ?? []).map((item) => {
    const target = facts.targets.find((other) => other.kind === "path" && other.value === item.path);
    return { value: item.path, name: baseName(item.path), isDir: item.isDir ?? target?.isDir, place: placeOf(item.path, item.place ?? target?.place), ...(target?.size !== undefined ? { size: target.size } : {}) };
  });
  const pathTargets: PathInfo[] = facts.targets
    .filter((target) => target.kind === "path")
    .map((target) => ({ value: target.value, name: baseName(target.value), isDir: target.isDir, place: placeOf(target.value, target.place), ...(target.size !== undefined ? { size: target.size } : {}) }));
  const paths = fromPaths.length ? fromPaths : pathTargets;
  const deleted = facts.targets.filter((target) => target.kind === "path" && target.action === "delete").map((target) => pathTargets.find((item) => item.value === target.value)!);
  const remoteDelete = facts.targets.find((target) => target.kind === "branch" && target.action === "delete" && target.remote !== undefined);
  const branch = facts.targets.find((target) => target.kind === "branch" && /push/.test(target.action ?? ""));
  return { facts, category, paths, deleted, ...(branch ? { branch } : {}), ...(remoteDelete ? { remoteDelete } : {}), grades: facts.grades ?? [], ...(commandRow(facts) ? { command: commandRow(facts) } : {}) };
}

function resolve<T>(value: T | ((x: Ctx) => T), x: Ctx): T {
  return typeof value === "function" ? (value as (x: Ctx) => T)(x) : value;
}

function undoField(undo: Undo, lang: Lang): string {
  const level = UNDO_LEVELS[undo.level][lang];
  if (!undo.how) return level;
  return lang === "en" ? `${level} (${undo.how.en})` : `${level}（${undo.how.zh}）`;
}

export function permissionCard(input: CardFacts): PermissionCard {
  const facts: Facts = { ...input, targets: input.targets ?? [] };
  const { shown } = categoriesOf(facts);
  const x = context(facts, shown);
  const row = ACTIONS.find((item) => item.when(x))!;
  const note = facts.review?.state === "asked" && facts.review.note ? capped(facts.review.note, NOTE_MAX) : undefined;
  const lang = cardLanguage(facts.owner?.words);
  const purpose = facts.purpose?.trim() ? capped(facts.purpose.trim(), PURPOSE_MAX) : undefined;
  const owner = ownerLine(facts);
  const requester = [facts.requester?.runtime, facts.requester?.model, facts.requester?.session].filter((part): part is string => Boolean(part?.trim()));
  const text = (lang: Lang): CardText => {
    const slots = row.slots?.(x, lang) ?? {};
    const header = row.header ?? CATEGORIES[shown];
    const fields: Segment[][] = [
      [l(FIELD_LABELS.requester[lang]), t(requester.length ? requester.join(" · ") : REQUESTER_FALLBACK[lang])],
      [l(FIELD_LABELS.target[lang]), ...targetField(x, lang)],
      [l(FIELD_LABELS.purpose[lang]), ...purposeField(facts, purpose, lang)],
      [l(FIELD_LABELS.effect[lang]), ...fill(resolve(row.effect, x)[lang], slots)],
      [l(FIELD_LABELS.undo[lang]), t(undoField(resolve(row.undo, x), lang))],
    ];
    const more: Segment[][] = [];
    if (facts.cwd && facts.kind !== "access") more.push([l(FIELD_LABELS.cwd[lang]), c(facts.cwd)]);
    more.push([l(FIELD_LABELS.lasting[lang]), ...lastingRow(facts, lang)]);
    if (note) more.push([l(FIELD_LABELS.note[lang]), t(note)]);
    return {
      risk: header[lang],
      title: fill(resolve(row.title, x)[lang], slots),
      why: merged([l(FIELD_LABELS.required[lang]), t(requiredText(facts, lang))]),
      relation: fields.map(merged),
      fold: [t(DETAILS[lang])],
      heading: HEADING[lang],
      bodyLabel: (facts.kind === "access" && (facts.paths?.length ?? 0) > 1 ? { en: "Paths", zh: "路径" } : BODY_LABELS[facts.kind])[lang],
      more: more.map(merged),
    };
  };
  const card: PermissionCard = {
    version: 1,
    lang,
    category: shown,
    ...(facts.floor && CARD_FLOORS.has(facts.floor.id) ? { floor: facts.floor.id } : {}),
    ...(facts.review && facts.review.state in { asked: 1, unavailable: 1, paused: 1 } ? { review: facts.review.state as PermissionCard["review"] } : {}),
    ...(facts.review?.state === "unavailable" && facts.review.cause ? { reviewCause: facts.review.cause } : {}),
    ...(facts.review?.concern ? { concern: facts.review.concern } : {}),
    text: { en: text("en"), zh: text("zh") },
    targets: facts.targets.map((target) => ({ kind: target.kind, value: target.value, ...(target.mark ? { mark: target.mark } : {}) })),
    details: { body: marked(bodyText(facts), facts.targets), ...(facts.diff ? { change: facts.diff.length > CHANGE_MAX ? `${facts.diff.slice(0, CHANGE_MAX)}\n…` : facts.diff } : {}) },
    ...(purpose ? { purpose } : {}),
    ...(owner ? { owner } : {}),
    ...(note ? { judgeNote: note } : {}),
    ...(facts.lasting && !facts.asksEveryCall ? { lasting: facts.lasting } : {}),
  };
  return card;
}

function ownerLine(facts: CardFacts): PermissionCard["owner"] | undefined {
  const words = facts.owner?.words ?? [];
  const latest = words.at(-1);
  if (!latest) return undefined;
  const consent = facts.owner?.consent ?? undefined;
  const said = consent ?? { quote: latest.text, source: latest.source };
  const quote = capped(said.quote.trim().split("\n")[0].trim(), 60);
  // "Not mentioned" only on a judgement of intent (fixes 2026-12, item 8): the reviewing model asked on a
  // concern that means "the owner didn't ask for that" (judge.ts `answeredByConsent`). Literal matching of the
  // owner's words is no such judgement, so without one the card asserts nothing either way.
  const concern = facts.review?.state === "asked" ? facts.review.concern : undefined;
  const notAsked = concern !== undefined && (CONCERNS as readonly string[]).includes(concern) && answeredByConsent(concern as Concern);
  return { quote, source: said.source, match: consent ? "covered" : notAsked ? "not-mentioned" : "unknown" };
}

// --- Tools (the tool table) ------------------------------------------------------------

/** A tool request's row: its category, title, effect and reversibility, placeholders filled from the input. */
export interface ToolRow {
  category: string;
  en: string;
  zh: string;
  effect?: Words;
  undo?: Undo;
}

/**
 * Claude Code's built-ins the policy asks about, and the default for an MCP or extension tool (data).
 * `{key}` is the input's value at that key (capped; a path's last component), `{tool}` the tool's name;
 * backticks mark code. `host`: where the tool acts, when its input names no URL.
 */
export const TOOL_CARDS: readonly { tool: string; when?: (input: Record<string, unknown>) => boolean; category: string; en: string; zh: string; effect: Words; undo: Undo; host?: string; action: string }[] = [
  {
    tool: "Artifact",
    when: (input) => input.action === "delete",
    category: "deletes-remote",
    en: "Delete published artifact on claude.ai",
    zh: "删除 claude.ai 上已发布的 Artifact",
    effect: { en: "The artifact's link stops working for everyone", zh: "该 Artifact 的链接对所有人失效" },
    undo: { level: "irreversible", how: { en: "a deleted artifact cannot be restored", zh: "已删除的 Artifact 无法恢复" } },
    host: "claude.ai",
    action: "delete",
  },
  {
    tool: "Artifact",
    category: "leaves-machine",
    en: "Publish `{file_path}` on claude.ai",
    zh: "在 claude.ai 上发布 `{file_path}`",
    effect: { en: "Anyone with the link can open the page", zh: "持有链接的人均可打开该页面" },
    undo: { level: "recoverable", how: { en: "delete the artifact; copies already made remain", zh: "删除该 Artifact；已产生的副本仍会保留" } },
    host: "claude.ai",
    action: "publish",
  },
  {
    tool: "WebFetch",
    category: "new-site",
    en: "Fetch web page from {url}",
    zh: "获取网页 {url}",
    effect: { en: "The page's contents are sent to the model provider", zh: "页面内容将发送给模型服务商" },
    undo: { level: "none", how: { en: "nothing on this machine changes", zh: "不改动本机" } },
    action: "reach",
  },
  {
    tool: "WebSearch",
    category: "new-site",
    en: "Search the web for `{query}`",
    zh: "网页搜索 `{query}`",
    effect: { en: "The query is sent to a web search service", zh: "查询内容将发送给网页搜索服务" },
    undo: IRRECALLABLE,
    action: "send",
  },
  ...artifactCards(),
];

/** What each use of a Claude Artifacts tool does, for the card (claude-artifacts.ts). */
function artifactCards() {
  const uses: Record<ArtifactUse, { category: string; effect: Words; undo: Undo; action: string }> = {
    publish: {
      category: "leaves-machine",
      effect: { en: "The content leaves this machine and is kept on claude.ai", zh: "内容将离开本机并保存在 claude.ai" },
      undo: { level: "recoverable", how: { en: "publish an earlier version or delete the artifact; copies already made remain", zh: "发布较早的版本或删除该 Artifact；已产生的副本仍会保留" } },
      action: "publish",
    },
    delete: {
      category: "deletes-remote",
      effect: { en: "It stops working for everyone who can open the artifact", zh: "所有能打开该 Artifact 的人都将无法再使用它" },
      undo: { level: "irreversible", how: { en: "a deleted artifact or asset cannot be restored", zh: "已删除的 Artifact 或资源无法恢复" } },
      action: "delete",
    },
    "read-other": {
      category: "new-site",
      effect: { en: "A page another person wrote is read into the chat", zh: "他人编写的页面内容将被读入对话" },
      undo: READ_ONLY,
      action: "read",
    },
    read: {
      category: "new-site",
      effect: { en: "Your artifacts on claude.ai are read into the chat", zh: "你在 claude.ai 上的 Artifact 将被读入对话" },
      undo: READ_ONLY,
      action: "read",
    },
    pin: {
      category: "uses-tool",
      effect: { en: "Only your own claude.ai sidebar changes", zh: "只改动你自己的 claude.ai 侧边栏" },
      undo: { level: "recoverable", how: { en: "pin or unpin it again", zh: "再次固定或取消固定即可" } },
      action: "use",
    },
  };
  return ARTIFACT_TOOLS.filter((row) => row.use).map((row) => ({ tool: `${ARTIFACTS_PREFIX}${row.name}`, en: row.en!, zh: row.zh!, host: "claude.ai", ...uses[row.use!] }));
}

const TOOL_DEFAULT = {
  category: "uses-tool",
  en: "Use external tool {tool}",
  zh: "使用外部工具 {tool}",
  effect: { en: "Unknown: the tool is not part of Cypher, so its effect cannot be checked", zh: "未知：该工具不属于 Cypher，无法核实其影响" },
  undo: { level: "depends", how: { en: "see Details", zh: "见详情" } } as Undo,
  action: "use",
} as const;

const PLACEHOLDER_MAX = 80;

function filled(template: string, tool: string, input: Record<string, unknown>): string {
  // `{a|b}`: the first of those keys that has a value; `a.0.b`: a value inside the input.
  return template.replace(/\{([\w.|]+)\}/g, (_, keys: string) => {
    if (keys === "tool") return `{tool}`;
    for (const key of keys.split("|")) {
      const value = key.split(".").reduce<unknown>((at, part) => (at && typeof at === "object" ? (at as Record<string, unknown>)[part] : undefined), input);
      if (typeof value !== "string" || !value.trim()) continue;
      // A path reads by its name: the full path is in Details.
      return capped(key.endsWith("path") ? baseName(value.trim()) : value.trim(), PLACEHOLDER_MAX);
    }
    return "…";
  });
}

function tableRow(tool: string, input: Record<string, unknown>) {
  return TOOL_CARDS.find((row) => row.tool === tool && (row.when?.(input) ?? true));
}

/** The tool table's row for a call (`TOOL_CARDS`, else the MCP default), filled from its input. */
export function toolCardRow(tool: string, input: unknown): ToolRow {
  const values = input && typeof input === "object" ? (input as Record<string, unknown>) : {};
  const row = tableRow(tool, values) ?? TOOL_DEFAULT;
  return { category: row.category, en: filled(row.en, tool, values), zh: filled(row.zh, tool, values), effect: row.effect, undo: row.undo };
}

/** The hosts a tool call acts on: its row's, else the hosts of the URLs in its input (each once). */
export function toolTargets(tool: string, input: unknown): CardTarget[] {
  const values = input && typeof input === "object" ? (input as Record<string, unknown>) : {};
  const row = tableRow(tool, values);
  const action = row?.action ?? TOOL_DEFAULT.action;
  const hosts = row?.host ? [row.host] : urlHosts(Object.values(values).filter((value): value is string => typeof value === "string"));
  return hosts.map((host) => ({ kind: "host", value: host, action, mark: "outside-host" }));
}

/** The hosts of `scheme://host` operands, lower-cased, each once (§8.1: the host from a line's URL operands). */
export function urlHosts(words: readonly string[]): string[] {
  const out: string[] = [];
  for (const word of words) {
    for (const match of word.matchAll(/\b[a-z][a-z0-9+.-]*:\/\/(?:[^/@\s]*@)?(\[[^\]]+\]|[^/:?#\s'"]+)/gi)) {
      const host = match[1].toLowerCase();
      if (host && !out.includes(host)) out.push(host);
    }
  }
  return out;
}
