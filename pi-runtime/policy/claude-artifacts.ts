/**
 * Claude Code's Artifacts tools (CLI 2.1.341 and later): what a Claude chat may use, as one table
 * (docs/development/claude-sdk-artifacts.md). Everything else derives from it:
 *   - the Claude driver's allowlist and `disallowedTools` (claude-driver/driver.ts);
 *   - how the permission policy decides a call (claude-driver/claude-host.ts `decide`);
 *   - the permission card's tool rows (card.ts `TOOL_CARDS`);
 *   - the check that the installed SDK offers nothing the table does not classify
 *     (claude-driver/artifacts.test.mjs, its recorded `init` fixture).
 *
 * Up to CLI 2.1.321 Artifacts was one built-in tool, `Artifact` (actions publish, read, list,
 * delete, pin, unpin, quickstart; publish also took `asset`, `from_url`/`asset_ids`, `files`
 * copied from another artifact, `type_url` and `capabilities`), beside `ArtifactComments` and
 * `ArtifactData`, which the driver refused (D4). From 2.1.341 the built-in `Artifact` in the
 * `tools` option switches on a dynamic MCP server, `claude-artifacts`, with one tool per
 * operation. Owner decision 2026-12-12: only the tools an old `Artifact` call could stand for are
 * offered; the rest are never offered to the model (`disallowedTools`), so they never ask. Owner
 * decision 2026-12-12 (second round): `declare_capabilities` is off too, though old publish took
 * `capabilities` (docs/development/claude-sdk-artifacts-2.md).
 */

export const ARTIFACTS_SERVER = "claude-artifacts";
export const ARTIFACTS_PREFIX = `mcp__${ARTIFACTS_SERVER}__`;
/** The built-in that switches the server on (the `tools` option; ask rules also name it so). */
export const ARTIFACTS_SWITCH = "Artifact";
/**
 * 2.1.321's comment and data built-ins. CLI 2.1.346 still offers them beside `Artifact` when the server
 * is not there (signed out: init `Artifact, ArtifactComments, ArtifactData, …`, recorded in the
 * fixture's `signedOutInitTools`), so they stay in `disallowedTools`, refused as before (D4).
 */
export const ARTIFACT_BUILTINS_OFF: readonly string[] = ["ArtifactComments", "ArtifactData"];

/**
 * How an allowed tool is decided:
 *   - `publish`: sends content to claude.ai, or changes what an artifact holds;
 *   - `delete`: removes something published, for everyone;
 *   - `read-other`: reads a page another person wrote (Claude Code itself asks before each one);
 *     these three ask the owner on every call, at every level (D4);
 *   - `read`: reads the owner's own artifacts, listings or fixed guidance;
 *   - `pin`: changes only the owner's own sidebar list;
 *     these two are decided as any MCP tool (the tool gate: its setting, the floor, the judge).
 */
export type ArtifactUse = "publish" | "delete" | "read-other" | "read" | "pin";

export type ArtifactTool = {
  /** The server's tool name (`mcp__claude-artifacts__<name>`). */
  name: string;
  /** What it stands for in 2.1.321: an `Artifact` action, or the tool that was refused. */
  was: string;
  /** Allowed: how it is decided. */
  use?: ArtifactUse;
  /** Off: why (never offered to the model). */
  off?: string;
  /** The card's title (`{a|b}`: the first of those input keys that has a value). */
  en?: string;
  zh?: string;
};

const SUBJECT = "`{artifact_title|title|slug}`";

/** Every tool the server lists (CLI 2.1.346, recorded in claude-driver/fixtures/claude-artifacts-tools.json). */
export const ARTIFACT_TOOLS: readonly ArtifactTool[] = [
  // Publishing: `Artifact` publish and its options.
  { name: "publish_files", was: "publish (file_path, files)", use: "publish", en: `Publish \`{title|slug|files.0.path}\` on claude.ai`, zh: `在 claude.ai 上发布 \`{title|slug|files.0.path}\`` },
  { name: "publish_version", was: "publish (a page)", use: "publish", en: "Publish `{title|slug}` on claude.ai", zh: "在 claude.ai 上发布 `{title|slug}`" },
  { name: "edit_version", was: "publish (republish an edited page)", use: "publish", en: `Publish a new version of ${SUBJECT} on claude.ai`, zh: `在 claude.ai 上发布 ${SUBJECT} 的新版本` },
  { name: "create_from_type", was: "publish with type_url", use: "publish", en: "Create artifact `{title|slug}` on claude.ai", zh: "在 claude.ai 上创建 Artifact `{title|slug}`" },
  { name: "upload_asset", was: "publish with asset: true", use: "publish", en: `Upload files to ${SUBJECT} on claude.ai`, zh: `向 claude.ai 上的 ${SUBJECT} 上传文件` },
  { name: "copy_asset", was: "publish with asset: true, from_url and asset_ids", use: "publish", en: `Copy assets into ${SUBJECT} on claude.ai`, zh: `将资源复制到 claude.ai 上的 ${SUBJECT}` },
  { name: "copy_file", was: "publish with files copied from another artifact", use: "publish", en: `Copy files into ${SUBJECT} on claude.ai`, zh: `将文件复制到 claude.ai 上的 ${SUBJECT}` },
  // Deleting: `Artifact` delete (CLAUDE_CODE_ARTIFACT_DELETE).
  { name: "delete_artifact", was: "delete", use: "delete", en: `Delete published artifact ${SUBJECT} on claude.ai`, zh: `删除 claude.ai 上已发布的 Artifact ${SUBJECT}` },
  { name: "delete_asset", was: "delete with path (an asset id)", use: "delete", en: `Delete an asset of ${SUBJECT} on claude.ai`, zh: `删除 claude.ai 上 ${SUBJECT} 的资源` },
  // Reading someone else's page: `Artifact` read of an artifact the owner does not own.
  { name: "read_shared_artifact", was: "read (another person's artifact)", use: "read-other", en: `Read another person's artifact ${SUBJECT} on claude.ai`, zh: `读取 claude.ai 上他人的 Artifact ${SUBJECT}` },
  // Reading the owner's own: `Artifact` read, list, quickstart.
  { name: "read_artifact", was: "read", use: "read", en: `Read artifact ${SUBJECT} on claude.ai`, zh: `读取 claude.ai 上的 Artifact ${SUBJECT}` },
  { name: "get_artifact", was: "read (its state)", use: "read", en: `Read the state of ${SUBJECT} on claude.ai`, zh: `读取 claude.ai 上 ${SUBJECT} 的状态` },
  { name: "read_file", was: "read with path or paths", use: "read", en: `Read files of ${SUBJECT} on claude.ai`, zh: `读取 claude.ai 上 ${SUBJECT} 的文件` },
  { name: "read_asset", was: "read with path (an asset id)", use: "read", en: `Read an asset of ${SUBJECT} on claude.ai`, zh: `读取 claude.ai 上 ${SUBJECT} 的资源` },
  { name: "read_declaration", was: "read (what publish's capabilities declared)", use: "read", en: `Read what ${SUBJECT} may use on claude.ai`, zh: `读取 claude.ai 上 ${SUBJECT} 可使用的能力` },
  { name: "describe_type", was: "read with type_url", use: "read", en: "Read artifact type `{slug}` on claude.ai", zh: "读取 claude.ai 上的 Artifact 类型 `{slug}`" },
  { name: "list_artifacts", was: "list (mine, shared, all)", use: "read", en: "List artifacts on claude.ai", zh: "列出 claude.ai 上的 Artifact" },
  { name: "list_files", was: "list with scope files", use: "read", en: `List the files of ${SUBJECT} on claude.ai`, zh: `列出 claude.ai 上 ${SUBJECT} 的文件` },
  { name: "list_assets", was: "list with scope assets", use: "read", en: `List the assets of ${SUBJECT} on claude.ai`, zh: `列出 claude.ai 上 ${SUBJECT} 的资源` },
  { name: "list_types", was: "list with scope types", use: "read", en: "List artifact types on claude.ai", zh: "列出 claude.ai 上的 Artifact 类型" },
  { name: "guide", was: "quickstart", use: "read", en: "Read artifact guidance from claude.ai", zh: "读取 claude.ai 的 Artifact 指南" },
  { name: "describe_capabilities", was: "quickstart (the capabilities a page may declare)", use: "read", en: "Read what artifact pages may use on claude.ai", zh: "读取 claude.ai 上 Artifact 页面可使用的能力" },
  // The owner's own sidebar: `Artifact` pin, unpin.
  { name: "pin_artifact", was: "pin", use: "pin", en: `Pin ${SUBJECT} in the claude.ai sidebar`, zh: `在 claude.ai 侧边栏固定 ${SUBJECT}` },
  { name: "unpin_artifact", was: "unpin", use: "pin", en: `Unpin ${SUBJECT} from the claude.ai sidebar`, zh: `从 claude.ai 侧边栏取消固定 ${SUBJECT}` },
  // Off: what 2.1.321 kept in ArtifactData, which the driver refused (D4).
  ...["db_get", "db_list", "db_profiles", "db_query", "db_rules_get", "db_str_replace", "db_usage", "db_whoami", "db_write"].map((name) => ({ name, was: "ArtifactData (refused)", off: "an artifact's database: ArtifactData was never offered" })),
  // Off: what 2.1.321 kept in ArtifactComments, which the driver refused (D4).
  ...["read_comments", "read_all_comments", "reply_comment", "reply_shared_comment", "resolve_comment"].map((name) => ({ name, was: "ArtifactComments (refused)", off: "comments: ArtifactComments was never offered" })),
  { name: "watch", was: "ArtifactComments (refused)", off: "wakes a chat on comments, which are off; only a cloud session can be woken" },
  { name: "unwatch", was: "ArtifactComments (refused)", off: "the other half of watch" },
  // Off (owner, 2026-12-12): what a page may use. Old publish took `capabilities`, but this lets a
  // page use connectors, uploads and its own database, wider than the old Artifact tool.
  { name: "declare_capabilities", was: "publish with capabilities", off: "lets a page use connectors, uploads and its own database: wider than the old Artifact tool (owner, 2026-12-12)" },
  // Off: listed by the server but never offered to the model by Claude Code itself.
  { name: "authorize_upload", was: "none (Claude Code's own; not in init)", off: "not a model tool: Claude Code keeps it out of the model's list" },
];

export const ARTIFACT_TOOL_NAMES: ReadonlySet<string> = new Set(ARTIFACT_TOOLS.map((row) => `${ARTIFACTS_PREFIX}${row.name}`));
/** The tools a Claude chat with Artifacts on is offered (the driver's allowlist). */
export const ARTIFACT_ALLOWED: readonly string[] = ARTIFACT_TOOLS.filter((row) => row.use).map((row) => `${ARTIFACTS_PREFIX}${row.name}`);
/** The tools never offered (`disallowedTools`): they are removed from the model's list, so they never ask. */
export const ARTIFACT_DISALLOWED: readonly string[] = ARTIFACT_TOOLS.filter((row) => row.off).map((row) => `${ARTIFACTS_PREFIX}${row.name}`);

/** The table's row for a full tool name (`mcp__claude-artifacts__<name>`), allowed or off. */
export function artifactTool(fullName: string): ArtifactTool | undefined {
  if (!fullName.startsWith(ARTIFACTS_PREFIX)) return undefined;
  const name = fullName.slice(ARTIFACTS_PREFIX.length);
  return ARTIFACT_TOOLS.find((row) => row.name === name);
}

/** Whether the owner decides every call of this use (D4), at every level. */
export function asksEveryCall(use: ArtifactUse): boolean {
  return use === "publish" || use === "delete" || use === "read-other";
}

/** Why the owner is asked: the card's floor reason, by use. */
export const ASK_REASONS: Readonly<Record<"publish" | "delete" | "read-other", string>> = {
  publish: "it publishes to claude.ai, outside this machine",
  delete: "it deletes something published on claude.ai",
  "read-other": "it reads a page another person wrote on claude.ai",
};
