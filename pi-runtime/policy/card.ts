/**
 * The permission card (docs/design/permission-card.md): what a client shows above the unchanged
 * buttons of a permission dialog, built from the facts the policy's ask site established.
 *
 * `permissionCard(facts)` is pure. Every sentence is a template from the tables below (§4, §5),
 * written in English and Chinese; the only model text is the agent's stated purpose and the
 * reviewing model's note, each verbatim behind a label saying whose words they are. Clients
 * render `card.text[card.lang]` and hold no templates. Pinned by
 * `protocol/vectors/permission-card-v1.json`.
 */

import { answeredByConsent, CONCERNS } from "./judge.ts";
import type { Concern } from "./judge.ts";

/** The card's payload (§3). Strings, not enums, on the wire: an older client accepts a newer value. */
export interface PermissionCard {
  version: 1;
  lang: "en" | "zh";
  category: string;
  floor?: string;
  review?: "asked" | "unavailable" | "paused";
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
  risk: string;
  title: Segment[];
  why: Segment[];
  relation: Segment[][];
  fold: Segment[];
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
}

/** What an ask site knows (the vectors' `facts`; §8.1). */
export interface CardFacts {
  kind: "escalate" | "access" | "network" | "tool";
  tool: string;
  command?: string;
  /** The line's simple commands, as written. */
  commands?: string[];
  capability?: string;
  paths?: { path: string; zone?: string; guard?: string; match?: string; isDir?: boolean }[];
  domain?: string;
  toolInput?: unknown;
  diff?: string;
  dangerous?: boolean;
  /** The classifier's finding: its words and the category its kind reads as (risk.ts `categoryOf`). */
  finding?: { kind?: string; category?: string };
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
  purpose?: string;
  reason?: string;
  owner?: { words: { text: string; source: string }[]; checked: boolean; consent: { quote: string; source: string } | null };
  lasting?: CardLasting;
  /** The floor holds it on every call: no kept option is ever used (§5.4). */
  asksEveryCall?: boolean;
  /** Why only this run can be approved (core.ts `onceOnly`). */
  onceOnly?: string;
  /** The tool table's row for a tool request (`toolCardRow`). */
  toolRow?: ToolRow;
}

type Lang = "en" | "zh";
type Words = Record<Lang, string>;

// --- §4 categories ------------------------------------------------------------------

/** Each category: its label, and the noun of "doesn't ask for …" (§4.1). */
export const CATEGORIES: Readonly<Record<string, { en: string; zh: string; noun: Words }>> = {
  "leaves-machine": { zh: "内容离开本机", en: "Data leaves this machine", noun: { zh: "上传", en: "this upload" } },
  "new-site": { zh: "连接新的网站", en: "Reaches a new site", noun: { zh: "连接这个网站", en: "reaching this site" } },
  "deletes-outside": { zh: "删除项目以外的文件", en: "Deletes files outside the project", noun: { zh: "删除", en: "this deletion" } },
  "deletes-remote": { zh: "删除远程的内容", en: "Deletes something remote", noun: { zh: "删除", en: "this deletion" } },
  deletes: { zh: "删除或覆盖数据", en: "Deletes or overwrites data", noun: { zh: "删除", en: "this deletion" } },
  "permission-system": { zh: "改动权限系统", en: "Changes the permission system", noun: { zh: "改动权限设置", en: "a permission change" } },
  "sensitive-read": { zh: "读取敏感文件", en: "Reads a sensitive file", noun: { zh: "读取它", en: "this read" } },
  "sensitive-write": { zh: "写入敏感文件", en: "Writes a sensitive file", noun: { zh: "写入它", en: "this write" } },
  "outside-read": { zh: "读取项目以外的文件", en: "Reads outside the project", noun: { zh: "读取它", en: "this read" } },
  "outside-write": { zh: "写入项目以外的文件", en: "Writes outside the project", noun: { zh: "写入它", en: "this write" } },
  "runs-later": { zh: "改动会自动运行的文件", en: "Changes a file that runs code later", noun: { zh: "改动它", en: "this change" } },
  "cypher-data": { zh: "改动 Cypher 自己的数据", en: "Changes Cypher's own data", noun: { zh: "改动它", en: "this change" } },
  "machine-setup": { zh: "改动这台机器的设置", en: "Changes this machine's setup", noun: { zh: "改动这台机器", en: "this change" } },
  "other-task": { zh: "动到别的聊天的东西", en: "Touches another chat's work", noun: { zh: "动别的聊天的东西", en: "touching that work" } },
  unreadable: { zh: "运行读不懂的代码", en: "Runs code Cypher can't read", noun: { zh: "运行这条命令", en: "this command" } },
  "outside-sandbox": { zh: "在沙盒外运行", en: "Runs outside the sandbox", noun: { zh: "运行这条命令", en: "this command" } },
  "uses-tool": { zh: "使用工具", en: "Uses a tool", noun: { zh: "使用这个工具", en: "this tool" } },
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

/** The card's category (§4.2), and the one its fact sentence is about (rule 3's concern never gives a fact). */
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

/** A template's backticked spans as code (`Publish \`{file_path}\` on claude.ai`). */
function templated(text: string): Segment[] {
  return text.split("`").map((part, at) => (at % 2 === 1 ? c(part) : t(part)));
}

/** At most `max` characters, the last an ellipsis. */
export function capped(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max - 1).join("")}…` : text;
}

// --- §5.1 the title -----------------------------------------------------------------

const DIRECTORY_MOVES: ReadonlySet<string> = new Set(["cd", "pushd", "popd"]);

/** The parsed line's commands that do something (directory moves left out). */
function acting(facts: CardFacts): string[] {
  return (facts.commands ?? []).filter((text) => !DIRECTORY_MOVES.has(text.trim().split(/\s+/)[0] ?? ""));
}

/** What a file tool does to a path, by tool (else by capability). */
const FILE_VERBS: Readonly<Record<string, Words>> = {
  read: { en: "Read", zh: "读取" },
  ls: { en: "List", zh: "列出" },
  find: { en: "Search", zh: "查找" },
  grep: { en: "Search", zh: "搜索" },
  request_permission: { en: "Access", zh: "访问" },
  write: { en: "Write", zh: "写入" },
};

/** Folders, files, or both (or unknown). */
function pathNoun(targets: readonly CardTarget[]): "folder" | "file" | "item" {
  if (targets.length && targets.every((target) => target.isDir === true)) return "folder";
  if (targets.length && targets.every((target) => target.isDir === false)) return "file";
  return "item";
}

const NOUNS = {
  one: { folder: { en: "This folder is", zh: "这个文件夹" }, file: { en: "This file is", zh: "这个文件" }, item: { en: "This item is", zh: "这一项" } },
  many: { folder: { en: "These folders are", zh: "这些文件夹" }, file: { en: "These files are", zh: "这些文件" }, item: { en: "These items are", zh: "这些项" } },
  count: { folder: { en: "folders", zh: "个文件夹" }, file: { en: "files", zh: "个文件" }, item: { en: "items", zh: "项" } },
} as const;

/** The deepest folder holding every path (by `/` components of their parents). */
function commonParent(paths: readonly string[]): string {
  const parents = paths.map((path) => path.split("/").slice(0, -1));
  const first = parents[0] ?? [];
  let n = 0;
  while (n < first.length && parents.every((parts) => parts[n] === first[n])) n++;
  const common = first.slice(0, n).join("/");
  return common === "" && first[0] === "" && n > 0 ? "/" : common;
}

type Facts = CardFacts & { targets: CardTarget[] };

/** What the title rows read. */
interface TitleContext {
  facts: Facts;
  category: string;
  deleted: CardTarget[];
}

const TITLES: readonly { when: (x: TitleContext) => boolean; en: (x: TitleContext) => Segment[]; zh: (x: TitleContext) => Segment[] }[] = [
  {
    when: (x) => x.category === "leaves-machine" && x.facts.secret?.host !== undefined,
    en: (x) => [t("Send "), c(x.facts.secret!.name), t(` to ${x.facts.secret!.host}`)],
    zh: (x) => [t("把 "), c(x.facts.secret!.name), t(` 发到 ${x.facts.secret!.host}`)],
  },
  {
    when: (x) => x.category === "leaves-machine" && x.facts.secret?.sink !== undefined,
    en: (x) => [t("Send "), c(x.facts.secret!.name), t(" off this machine with "), c(x.facts.secret!.sink!)],
    zh: (x) => [t("用 "), c(x.facts.secret!.sink!), t(" 把 "), c(x.facts.secret!.name), t(" 发出本机")],
  },
  {
    when: (x) => remoteBranch(x) !== undefined,
    en: (x) => [t("Delete the remote branch "), c(remoteBranch(x)!.value), t(` on ${remoteBranch(x)!.remote}`)],
    zh: (x) => [t("删除远程分支 "), c(remoteBranch(x)!.value), t(`（${remoteBranch(x)!.remote}）`)],
  },
  {
    when: (x) => deletedPaths(x).length === 1,
    en: (x) => [t("Delete "), c(deletedPaths(x)[0].value)],
    zh: (x) => [t("删除 "), c(deletedPaths(x)[0].value)],
  },
  {
    when: (x) => deletedPaths(x).length > 1 && commonParent(deletedPaths(x).map((target) => target.value)) !== "",
    en: (x) => [t(`Delete ${deletedPaths(x).length} ${NOUNS.count[pathNoun(deletedPaths(x))].en} in `), c(commonParent(deletedPaths(x).map((target) => target.value)))],
    zh: (x) => [t("删除 "), c(commonParent(deletedPaths(x).map((target) => target.value))), t(` 里的 ${deletedPaths(x).length} ${NOUNS.count[pathNoun(deletedPaths(x))].zh}`)],
  },
  {
    when: (x) => x.category === "permission-system" && systemPath(x.facts) !== undefined,
    en: (x) => [t("Change "), c(systemPath(x.facts)!)],
    zh: (x) => [t("改动 "), c(systemPath(x.facts)!)],
  },
  {
    when: (x) => x.facts.kind === "network" && x.facts.domain !== undefined,
    en: (x) => [t(`Reach ${x.facts.domain}`)],
    zh: (x) => [t(`连接 ${x.facts.domain}`)],
  },
  {
    when: (x) => x.facts.kind === "access" && (x.facts.paths?.length ?? 0) > 0,
    en: (x) => [t(`${fileVerb(x.facts).en} `), c(x.facts.paths![0].path), t(x.facts.paths!.length > 1 ? ` and ${x.facts.paths!.length - 1} more` : "")],
    zh: (x) => [t(`${fileVerb(x.facts).zh} `), c(x.facts.paths![0].path), t(x.facts.paths!.length > 1 ? ` 等 ${x.facts.paths!.length} 个路径` : "")],
  },
  {
    when: (x) => x.facts.kind === "tool" && x.facts.toolRow !== undefined,
    en: (x) => templated(x.facts.toolRow!.en),
    zh: (x) => templated(x.facts.toolRow!.zh),
  },
  {
    when: (x) => acting(x.facts).length > 0,
    en: (x) => {
      const commands = acting(x.facts);
      const more = commands.length - 1;
      return [t("Run "), c(capped(commands[0], 80)), t(more > 0 ? ` and ${more} more command${more === 1 ? "" : "s"} outside the sandbox` : " outside the sandbox")];
    },
    zh: (x) => {
      const commands = acting(x.facts);
      return [t("在沙盒外运行 "), c(capped(commands[0], 80)), t(commands.length > 1 ? ` 等 ${commands.length} 条命令` : "")];
    },
  },
  {
    when: () => true,
    en: (x) => [t(x.facts.kind === "tool" ? "Use " : "Run "), c(capped(x.facts.kind === "tool" ? x.facts.tool : (x.facts.command ?? x.facts.tool), 80))],
    zh: (x) => [t(x.facts.kind === "tool" ? "使用 " : "在沙盒外运行 "), c(capped(x.facts.kind === "tool" ? x.facts.tool : (x.facts.command ?? x.facts.tool), 80))],
  },
];

function deletedPaths(x: TitleContext): CardTarget[] {
  return x.deleted.filter((target) => target.kind === "path");
}

function remoteBranch(x: TitleContext): CardTarget | undefined {
  return x.deleted.find((target) => target.kind === "branch" && target.remote !== undefined);
}

function systemPath(facts: Facts): string | undefined {
  return facts.targets.find((target) => target.mark === "permission-system")?.value ?? (facts.kind === "access" ? facts.paths?.[0]?.path : undefined);
}

function fileVerb(facts: CardFacts): Words {
  return FILE_VERBS[facts.tool] ?? (facts.capability === "write" ? FILE_VERBS.write : FILE_VERBS.read);
}

// --- §5.2 why -------------------------------------------------------------------------

const ESCALATE_FACT: Record<Lang, Segment[]> = {
  en: [t("Outside the sandbox it runs as you, with your files, keys and network.")],
  zh: [t("沙盒外的命令以你的身份运行，能用到你的文件、密钥和网络。")],
};

const TOOL_FACT = (tool: string): Record<Lang, Segment[]> => ({
  en: [c(tool), t(" comes from outside Cypher, so Cypher can't tell what it does.")],
  zh: [c(tool), t(" 不是 Cypher 自带的工具，Cypher 看不出它会做什么。")],
});

/** The fact sentence: the first row for the request's kind and fact category, else the kind's own. */
const FACTS: readonly { kinds: readonly CardFacts["kind"][]; category: string; when?: (facts: Facts) => boolean; text: (facts: Facts, deleted: CardTarget[]) => Record<Lang, Segment[]> }[] = [
  {
    kinds: ["escalate"],
    category: "leaves-machine",
    when: (facts) => facts.secret !== undefined && (facts.secret.host !== undefined || facts.secret.sink !== undefined),
    text: ({ secret }) => {
      const { name, pattern, host, sink } = secret!;
      const what = pattern ? { en: [c(name), t(" is a secret file (it matches "), c(pattern), t(")")], zh: [c(name), t(" 是密钥文件（匹配 "), c(pattern), t("）")] } : { en: [c(name), t(" is a secret")], zh: [c(name), t(" 是密钥")] };
      return host
        ? { en: [...what.en, t(`, and this command sends it to ${host}.`)], zh: [...what.zh, t(`，这条命令会把它发到 ${host}。`)] }
        : { en: [...what.en, t(", and this command sends it off this machine with "), c(sink!), t(".")], zh: [...what.zh, t("，这条命令会用 "), c(sink!), t(" 把它发出本机。")] };
    },
  },
  {
    kinds: ["escalate"],
    category: "deletes-outside",
    when: (facts) => facts.targets.some((target) => target.kind === "path" && target.action === "delete"),
    text: (facts, deleted) => {
      const paths = deleted.filter((target) => target.kind === "path");
      const many = paths.length > 1;
      const noun = NOUNS[many ? "many" : "one"][pathNoun(paths)];
      const lost = facts.undoable === false;
      return {
        en: [t(`${noun.en} outside the current project${lost ? `, and deleting ${many ? "them" : "it"} can't be undone` : ""}.`)],
        zh: [t(`${noun.zh}不在当前项目里${lost ? "，删除后无法恢复" : ""}。`)],
      };
    },
  },
  {
    kinds: ["escalate"],
    category: "deletes-remote",
    text: () => ({ en: [t("This changes something beyond this machine that others can see.")], zh: [t("这会改动本机以外、别人也能看到的内容。")] }),
  },
  {
    kinds: ["escalate", "access", "tool"],
    category: "permission-system",
    text: (facts) => {
      const path = systemPath(facts);
      return path ? { en: [c(path), t(" is part of the permission system itself.")], zh: [c(path), t(" 属于权限系统本身。")] } : { en: [t("It changes the permission system itself.")], zh: [t("它会改动权限系统本身。")] };
    },
  },
  {
    kinds: ["network"],
    category: "new-site",
    text: (facts) => ({ en: [t(`${facts.domain} isn't on the list of sites commands may reach.`)], zh: [t(`${facts.domain} 不在允许连接的网站里。`)] }),
  },
  {
    kinds: ["access"],
    category: "sensitive-read",
    text: (facts) => ({
      en: [t("It matches the sensitive-file rule "), c(matchOf(facts)), t(", and what it reads goes to the model provider.")],
      zh: [t("它匹配敏感文件规则 "), c(matchOf(facts)), t("，读到的内容会发给模型服务商。")],
    }),
  },
  {
    kinds: ["access"],
    category: "sensitive-write",
    text: (facts) => ({ en: [t("It matches the sensitive-file rule "), c(matchOf(facts)), t(".")], zh: [t("它匹配敏感文件规则 "), c(matchOf(facts)), t("。")] }),
  },
  {
    kinds: ["access"],
    category: "outside-read",
    text: (facts) => ({ en: [c(firstPath(facts)), t(" is outside the project folders, and what it reads goes to the model provider.")], zh: [c(firstPath(facts)), t(" 不在项目文件夹里，读到的内容会发给模型服务商。")] }),
  },
  {
    kinds: ["access"],
    category: "outside-write",
    text: (facts) => ({ en: [c(firstPath(facts)), t(" is outside the project folders.")], zh: [c(firstPath(facts)), t(" 不在项目文件夹里。")] }),
  },
  {
    kinds: ["access"],
    category: "runs-later",
    text: (facts) => ({ en: [c(firstPath(facts)), t(" holds code that runs later by itself (it matches "), c(matchOf(facts)), t(").")], zh: [c(firstPath(facts)), t(" 里的代码之后会自动运行（匹配 "), c(matchOf(facts)), t("）。")] }),
  },
  {
    kinds: ["access"],
    category: "cypher-data",
    text: (facts) => ({ en: [c(firstPath(facts)), t(" is the installed Cypher app's own data.")], zh: [c(firstPath(facts)), t(" 是已安装的 Cypher 自己的数据。")] }),
  },
];

function firstPath(facts: CardFacts): string {
  return facts.paths?.[0]?.path ?? "";
}

function matchOf(facts: CardFacts): string {
  return facts.paths?.find((item) => item.match)?.match ?? firstPath(facts);
}

function factSentence(facts: Facts, category: string, deleted: CardTarget[]): Record<Lang, Segment[]> {
  const row = FACTS.find((item) => item.kinds.includes(facts.kind) && item.category === category && (item.when?.(facts) ?? true));
  if (row) return row.text(facts, deleted);
  if (facts.kind === "tool") return facts.toolRow?.why ? { en: templated(facts.toolRow.why.en), zh: templated(facts.toolRow.why.zh) } : TOOL_FACT(facts.tool);
  if (facts.kind === "network") return FACTS.find((item) => item.category === "new-site")!.text(facts, deleted);
  if (facts.kind === "access") return FACTS.find((item) => item.kinds.includes("access") && item.category === requestCategory(facts))!.text(facts, deleted);
  return ESCALATE_FACT;
}

/** The reason sentence, by floor row, else by how the review went (§5.2). */
const FLOOR_REASONS: Readonly<Record<string, Words>> = {
  "secret-off-machine": { en: "This is a floor rule: it is never approved automatically.", zh: "这条属于底线规则，不会自动放行。" },
  "permission-system": { en: "This is a floor rule: it is never approved automatically.", zh: "这条属于底线规则，不会自动放行。" },
  "owner-rule": { en: "Your rules say to ask about this kind of request every time; it is never approved automatically.", zh: "按你的规则，这类请求每次都先问你，不会自动放行。" },
  "owner-denied": { en: "You denied a request like it in this chat and haven't asked for it since, so it is never approved automatically.", zh: "你在这个聊天里拒绝过类似的请求，之后没再要求，所以不会自动放行。" },
  "other-task": { en: "It touches another chat's or task's work that your words don't name, so it is never approved automatically.", zh: "它动到别的聊天或任务的东西，你的话里没有提到，所以不会自动放行。" },
};

const REVIEW_REASONS: Readonly<Record<string, Words>> = {
  unavailable: { en: "The reviewing model couldn't decide this time, so you decide.", zh: "判断模型这次没能给出结论，所以由你决定。" },
  paused: { en: "Automatic review is paused, so you decide.", zh: "自动审核已暂停，所以由你决定。" },
  // Why no reviewing model decided (`review.cause`, fixes 2026-12 item 3): a failure is no indecision.
  "unavailable:none": { en: "No working reviewing model is set up here, so you decide.", zh: "这里没有可用的判断模型，所以由你决定。" },
  "unavailable:auth": { en: "The reviewing model couldn't sign in or is out of quota, so you decide.", zh: "判断模型无法登录或额度已用完，所以由你决定。" },
  "unavailable:timeout": { en: "The reviewing model didn't answer in time, so you decide.", zh: "判断模型没有及时回应，所以由你决定。" },
  "unavailable:error": { en: "The reviewing model failed with an error, so you decide.", zh: "判断模型出错了，所以由你决定。" },
  "unavailable:unreadable": { en: "The reviewing model's answer couldn't be read, so you decide.", zh: "判断模型的回答无法读取，所以由你决定。" },
};

/** The causes `REVIEW_REASONS` has a row for: what a producer may put in `review.cause`. */
export const REVIEW_CAUSES = ["none", "auth", "timeout", "error", "unreadable"] as const;

const JUDGE_LABEL: Words = { en: "The reviewing model says: ", zh: "判断模型说：" };

function reasonSentence(facts: CardFacts, note: string | undefined): Record<Lang, Segment[]> {
  const floor = FLOOR_REASONS[facts.floor?.id ?? ""];
  if (floor) return { en: [t(floor.en)], zh: [t(floor.zh)] };
  const review = REVIEW_REASONS[`${facts.review?.state ?? ""}:${facts.review?.cause ?? ""}`] ?? REVIEW_REASONS[facts.review?.state ?? ""];
  if (review) return { en: [t(review.en)], zh: [t(review.zh)] };
  if (note) return { en: [l(JUDGE_LABEL.en), t(note)], zh: [l(JUDGE_LABEL.zh), t(note)] };
  return { en: [t(REVIEW_REASONS.unavailable.en)], zh: [t(REVIEW_REASONS.unavailable.zh)] };
}

// --- §5.3 relation, §5.4 fold, §5.5 details -----------------------------------------

const LABELS = {
  why: { en: "Why it asks: ", zh: "为什么问你：" },
  purpose: { en: "The agent says it's for: ", zh: "agent 说用途：" },
  owner: { en: "Your request: ", zh: "你的要求：" },
} as const;

const FOLDS: Readonly<Record<CardFacts["kind"], Words>> = {
  escalate: { en: "Full command", zh: "完整命令" },
  network: { en: "Full command", zh: "完整命令" },
  access: { en: "Full path", zh: "完整路径" },
  tool: { en: "Full input", zh: "完整输入" },
};

/** What the broadest kept option would allow (§5.4): the words before and after the pattern. */
const SCOPES: Readonly<Record<CardLasting["scope"], { en: [string, string]; zh: [string, string] }>> = {
  project: { en: ["would keep allowing ", " in this project"], zh: ["会在这个项目里一直允许 ", ""] },
  task: { en: ["would allow ", " until your next message"], zh: ["会在你下一条消息前允许 ", ""] },
  chat: { en: ["would allow ", " in this chat"], zh: ["会在这个聊天里允许 ", ""] },
  always: { en: ["would always allow ", ""], zh: ["会一直允许 ", ""] },
};

const EVERY_CALL: Words = { en: "asks every time", zh: "每次都会问你" };

function fold(facts: CardFacts, lang: Lang): Segment[] {
  const title = FOLDS[facts.kind][lang];
  if (facts.asksEveryCall) return [t(`${title} · ${EVERY_CALL[lang]}`)];
  const lasting = facts.lasting;
  if (!lasting || lasting.patterns.length === 0) return [t(title)];
  const [before, after] = SCOPES[lasting.scope][lang];
  const more = lasting.patterns.length - 1;
  const extra = more > 0 ? (lang === "en" ? ` and ${more} more` : ` 等 ${lasting.patterns.length} 条`) : "";
  return [t(`${title} · ${lasting.option} ${before}`), c(capped(lasting.patterns[0], 60)), t(`${extra}${after}`)];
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
const QUOTE_MAX = 60;
const NOTE_MAX = 400;

export function permissionCard(input: CardFacts): PermissionCard {
  const facts: Facts = { ...input, targets: input.targets ?? [] };
  const { shown, fact } = categoriesOf(facts);
  const label = CATEGORIES[shown];
  const deleted = facts.targets.filter((target) => target.action === "delete");
  const x: TitleContext = { facts, category: shown, deleted };
  const title = TITLES.find((row) => row.when(x))!;
  const note = facts.review?.state === "asked" && facts.review.note ? capped(facts.review.note, NOTE_MAX) : undefined;
  const factText = factSentence(facts, fact, deleted);
  const reasonText = reasonSentence(facts, note);
  const lang = cardLanguage(facts.owner?.words);
  const purpose = facts.purpose?.trim() ? capped(facts.purpose.trim(), PURPOSE_MAX) : undefined;
  const owner = ownerLine(facts);
  const text = (lang: Lang): CardText => {
    const relation: Segment[][] = [];
    if (purpose) relation.push([l(LABELS.purpose[lang]), t(facts.reason?.trim() ? (lang === "en" ? `${purpose} (${facts.reason.trim()})` : `${purpose}（${facts.reason.trim()}）`) : purpose)]);
    if (owner) relation.push([l(LABELS.owner[lang]), t(ownerSentence(owner, label.noun, lang))]);
    // The fact and the reason are one paragraph: an English sentence ends with a space before the next.
    const why = [l(LABELS.why[lang]), ...factText[lang], ...(lang === "en" ? [t(" ")] : []), ...reasonText[lang]];
    return { risk: label[lang], title: merged(title[lang](x)), why: merged(why), relation: relation.map(merged), fold: merged(fold(facts, lang)) };
  };
  const card: PermissionCard = {
    version: 1,
    lang,
    category: shown,
    ...(facts.floor && CARD_FLOORS.has(facts.floor.id) ? { floor: facts.floor.id } : {}),
    ...(facts.review && facts.review.state in { asked: 1, unavailable: 1, paused: 1 } ? { review: facts.review.state as PermissionCard["review"] } : {}),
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
  const quote = capped(said.quote.trim().split("\n")[0].trim(), QUOTE_MAX);
  // "It doesn't ask for this" only on a judgement of intent (fixes 2026-12, item 8): the reviewing model asked on a
  // concern that means "the owner didn't ask for that" (judge.ts `answeredByConsent`). Literal matching of the
  // owner's words is no such judgement, so without one the card asserts nothing either way.
  const concern = facts.review?.state === "asked" ? facts.review.concern : undefined;
  const notAsked = concern !== undefined && (CONCERNS as readonly string[]).includes(concern) && answeredByConsent(concern as Concern);
  return { quote, source: said.source, match: consent ? "covered" : notAsked ? "not-mentioned" : "unknown" };
}

function ownerSentence(owner: NonNullable<PermissionCard["owner"]>, noun: Words, lang: Lang): string {
  if (lang === "en") return `“${owner.quote}”.${owner.match === "covered" ? " This step matches it." : owner.match === "not-mentioned" ? ` It doesn't ask for ${noun.en}.` : ""}`;
  return `「${owner.quote}」${owner.match === "covered" ? "，和这一步一致。" : owner.match === "not-mentioned" ? `，没有要求${noun.zh}。` : "。"}`;
}

// --- Tools (§5.1 tool table) ------------------------------------------------------------

/** A tool request's row: its category, title and fact sentence, placeholders filled from the input. */
export interface ToolRow {
  category: string;
  en: string;
  zh: string;
  why?: Words;
}

/**
 * Claude Code's built-ins the policy asks about, and the default for an MCP or extension tool (data).
 * `{key}` is the input's value at that key (capped), `{tool}` the tool's name; backticks mark code.
 * `host`: where the tool acts, when its input names no URL.
 */
export const TOOL_CARDS: readonly { tool: string; when?: (input: Record<string, unknown>) => boolean; category: string; en: string; zh: string; why?: Words; host?: string; action: string }[] = [
  {
    tool: "Artifact",
    when: (input) => input.action === "delete",
    category: "deletes-remote",
    en: "Delete a published artifact on claude.ai",
    zh: "删除 claude.ai 上已发布的 Artifact",
    why: { en: "Once deleted, the link stops working.", zh: "删除后这个链接就失效了。" },
    host: "claude.ai",
    action: "delete",
  },
  {
    tool: "Artifact",
    category: "leaves-machine",
    en: "Publish `{file_path}` on claude.ai",
    zh: "把 `{file_path}` 发布到 claude.ai",
    why: { en: "Once published, anyone with its link can open it.", zh: "发布后，拿到链接的人都能打开它。" },
    host: "claude.ai",
    action: "publish",
  },
  {
    tool: "WebFetch",
    category: "new-site",
    en: "Fetch {url}",
    zh: "读取网页 {url}",
    why: { en: "It fetches this page from the internet, and what it reads goes to the model provider.", zh: "它会从网上读取这个网页，读到的内容会发给模型服务商。" },
    action: "reach",
  },
  {
    tool: "WebSearch",
    category: "new-site",
    en: "Search the web for `{query}`",
    zh: "搜索网页 `{query}`",
    why: { en: "It sends this query to a web search.", zh: "它会把这个查询发给网页搜索。" },
    action: "send",
  },
];

const TOOL_DEFAULT = { category: "uses-tool", en: "Use `{tool}`", zh: "使用 `{tool}`", action: "use" } as const;

const PLACEHOLDER_MAX = 80;

function filled(template: string, tool: string, input: Record<string, unknown>): string {
  return template.replace(/\{(\w+)\}/g, (_, key: string) => {
    if (key === "tool") return tool;
    const value = input[key];
    return typeof value === "string" && value.trim() ? capped(value.trim(), PLACEHOLDER_MAX) : "…";
  });
}

function tableRow(tool: string, input: Record<string, unknown>) {
  return TOOL_CARDS.find((row) => row.tool === tool && (row.when?.(input) ?? true));
}

/** The tool table's row for a call (`TOOL_CARDS`, else the MCP default), filled from its input. */
export function toolCardRow(tool: string, input: unknown): ToolRow {
  const values = input && typeof input === "object" ? (input as Record<string, unknown>) : {};
  const row = tableRow(tool, values);
  if (!row) return { category: TOOL_DEFAULT.category, en: filled(TOOL_DEFAULT.en, tool, values), zh: filled(TOOL_DEFAULT.zh, tool, values) };
  return { category: row.category, en: filled(row.en, tool, values), zh: filled(row.zh, tool, values), ...(row.why ? { why: { en: filled(row.why.en, tool, values), zh: filled(row.why.zh, tool, values) } } : {}) };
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
