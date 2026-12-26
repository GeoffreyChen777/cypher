import { ID_RE } from "../identifiers";

/** Notification data intentionally excludes prompts, titles and model output. */
export const NOTICE_DELAY_MS = 10_000;
export const ACTIVITY_LEASE_MS = 45_000;
/** Clock tolerance between the device that stamped a chat's synced seen
 * marker and the host that stamped the event (both are device clocks). */
export const SEEN_SLACK_MS = 2_000;
const INTERACTION_MS = 120_000;
export const SHORT_RUN_MS = 30_000;
/** How long an unanswered question (or Needs you item) stays deliverable. */
export const INPUT_EXPIRY_MS = 8 * 3_600_000;
/** Maximum age of a host-stamped terminal `botWork` / `botRoutines` outcome
 * so baseline sync or stale replay never emits notifications. */
export const OUTCOME_FRESH_MS = 300_000;
/** Window during which a follow-up workspace `topic_replied` turn on the same
 * topic chat is suppressed after a direct `plan_*` / `reminder` / `routine_*`
 * outcome notice. */
export const TOPIC_REPLY_DEDUPE_MS = 60_000;
/** Maximum Unicode scalar values kept in a sanitized APNs `projectName`. */
export const PROJECT_NAME_MAX_CHARS = 64;
/** Separator between sanitized `projectName` and semantic label in APNs titles. */
export const TITLE_SEPARATOR = " · ";
/** `SessionAsk.requestId` prefix identifying a blocked goal without leaking text. */
export const GOAL_ASK_PREFIX = "goal:";

export type NoticeKind = "completed" | "failed" | "input";
/** One item on a workspace's **Needs you** card (`cypher_proto::NeedsYou`):
 * a plan awaiting approval (work id), an action awaiting approval (approval
 * id), a peer answer drafted for review (exchange id), or one of the
 * workspace's hidden threads asking (that thread's chat id). */
export type NeedsKind = "plan" | "approval" | "review" | "asking";
export interface NeedsItem { kind: NeedsKind; id: string }
/** Workspace item routing kind carried in APNs `cypher.itemKind`. */
export type NotificationItemKind = NeedsKind | "routine";
export const NOTIFICATION_ITEM_KINDS: readonly NotificationItemKind[] = [
  "plan", "approval", "review", "asking", "routine"
];
export interface NoticeItem { kind: NotificationItemKind; id: string }
/** Closed Phase 1 origin kind (`cypher.sourceKind`). */
export type NotificationSourceKind = "session" | "topic" | "plan" | "routine" | "subagent";
export const NOTIFICATION_SOURCE_KINDS: readonly NotificationSourceKind[] = [
  "session", "topic", "plan", "routine", "subagent"
];
/** Closed Phase 1 semantic taxonomy (`cypher.eventKind`). */
export type NotificationEventKind =
  | "permission_warning"
  | "permission_command"
  | "permission_access"
  | "permission_network"
  | "permission_tool"
  | "question"
  | "goal_blocked"
  | "plan_proposed"
  | "bot_approval"
  | "peer_review"
  | "session_completed"
  | "session_failed"
  | "subagent_completed"
  | "subagent_failed"
  | "topic_replied"
  | "topic_failed"
  | "plan_completed"
  | "plan_failed"
  | "plan_stopped"
  | "reminder"
  | "routine_completed"
  | "routine_failed";
export const NOTIFICATION_EVENT_KINDS: readonly NotificationEventKind[] = [
  "permission_warning",
  "permission_command",
  "permission_access",
  "permission_network",
  "permission_tool",
  "question",
  "goal_blocked",
  "plan_proposed",
  "bot_approval",
  "peer_review",
  "session_completed",
  "session_failed",
  "subagent_completed",
  "subagent_failed",
  "topic_replied",
  "topic_failed",
  "plan_completed",
  "plan_failed",
  "plan_stopped",
  "reminder",
  "routine_completed",
  "routine_failed"
];
export type PermissionPromptKind = "escalate" | "access" | "network" | "tool";
export type PermissionTone = "neutral" | "warning";
export type NotificationScheduleKind = "once" | "daily" | "interval" | "manual";
export type NotificationRoutineOutcome = "done" | "failed";
export type NotificationWorkOutcome = "proposed" | "done" | "failed" | "stopped";
export type NotificationDropReason =
  | "muted"
  | "short_run"
  | "category_disabled"
  | "subagents_disabled"
  | "standing_routines_disabled";

/** The registry row kinds behind the record items (`bot_records.rs`). */
export const NEEDS_RECORD_KINDS: Readonly<Record<string, Exclude<NeedsKind, "asking">>> = {
  botWork: "plan", botApprovals: "approval", botExchanges: "review"
};
export interface NotificationSettings {
  mode: "smart" | "actionable" | "always" | "off";
  completed: boolean;
  failed: boolean;
  input: boolean;
  subagents: boolean;
  /** Opt-in toggle for standing workspace routine completions (`topicChatId == null`). */
  standingRoutines?: boolean;
  mutedProjects: string[];
}
export const defaultNotificationSettings = (): NotificationSettings => ({
  mode: "always", completed: true, failed: true, input: true, subagents: false,
  standingRoutines: false, mutedProjects: []
});
export interface Activity {
  clientId: string;
  platform: "desktop" | "ios";
  foreground: boolean;
  interactionAt: number;
  receivedAt: number;
  openedAt: number;
  chatId: string | null;
  sequence: number;
}
export interface Notice {
  id: string;
  chatId: string;
  projectId: string;
  kind: NoticeKind;
  eventKind?: NotificationEventKind;
  sourceKind?: NotificationSourceKind;
  /** `true` for a standing workspace routine (`topicChatId == null`). */
  standingRoutine?: boolean;
  child: boolean;
  run: string;
  at: number;
  expires: number;
  recipients: { id: string; lease: string }[];
  attempt: number;
  sessionStatus?: string;
  source?: "event" | "record";
  /** Host timestamp of the transition; the synced seen marker is compared
   * against it. Absent on events queued before this field existed. */
  eventAt?: number;
  /** `projectId` names a workspace (its `bots` row), not a project: the
   * notice belongs to a workspace topic chat. */
  workspace?: boolean;
  /** Item link for tap navigation (`itemKind` / `itemId`). Used by both active
   * Needs-you items (`needsActive: true`) and finished plan/routine outcome
   * notices (`needsActive: false`). */
  item?: NoticeItem;
  /** Whether `item` is an active Needs-you item that withdraws automatically
   * once decided/answered. Absent on persisted rows from before Phase 1 (where
   * `kind === "input"` with an `item` is treated as active). */
  needsActive?: boolean;
  /** For a plan's question (`item` names the plan's session): the chat
   * that asked, when it is a subagent's chat under that session. */
  from?: string;
}

/** Whether `notice` represents an active Needs-you item (as opposed to a
 * finished plan/routine outcome link or an ordinary session notice). */
export function isNeedsNotice(
  notice: Pick<Notice, "kind" | "item" | "needsActive">
): notice is { kind: NoticeKind; item: NeedsItem; needsActive?: boolean } {
  if (!notice.item || notice.item.kind === "routine") return false;
  if (notice.needsActive !== undefined) return notice.needsActive;
  return notice.kind === "input";
}

export function object(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error("invalid object");
  return value as Record<string, unknown>;
}
export function identifier(value: unknown): string {
  if (typeof value !== "string" || !ID_RE.test(value)) throw new Error("invalid identifier");
  return value;
}
export function parseSettings(value: unknown): NotificationSettings {
  const v = object(value);
  for (const key of ["completed", "failed", "input", "subagents"]) {
    if (typeof v[key] !== "boolean") throw new Error("invalid setting");
  }
  if (v.standingRoutines !== undefined && typeof v.standingRoutines !== "boolean") {
    throw new Error("invalid setting");
  }
  if (!Array.isArray(v.mutedProjects) || v.mutedProjects.length > 128) throw new Error("invalid project list");
  return {
    mode: "always", completed: v.completed as boolean,
    failed: v.failed as boolean, input: v.input as boolean, subagents: v.subagents as boolean,
    standingRoutines: v.standingRoutines ?? false,
    mutedProjects: [...new Set(v.mutedProjects.map(identifier))]
  };
}
export function parseActivity(value: unknown, previous: Activity | undefined, now: number): Activity {
  const v = object(value);
  const clientId = identifier(v.clientId);
  if (!["desktop", "ios"].includes(String(v.platform)) || typeof v.foreground !== "boolean" ||
      typeof v.sequence !== "number" || !Number.isSafeInteger(v.sequence) || v.sequence < 1 ||
      typeof v.interactionAgeMs !== "number" || !Number.isFinite(v.interactionAgeMs) ||
      v.interactionAgeMs < 0 || v.interactionAgeMs > 86_400_000) throw new Error("invalid activity");
  const chatId = v.chatId === null ? null : identifier(v.chatId);
  if (previous && previous.sequence >= v.sequence) return previous;
  return {
    clientId, sequence: v.sequence, platform: v.platform as Activity["platform"], foreground: v.foreground,
    interactionAt: now - v.interactionAgeMs, receivedAt: now, chatId,
    openedAt: v.foreground && (!previous?.foreground || previous.chatId !== chatId) ? now : previous?.openedAt ?? now
  };
}
export function active(activity: Activity, now: number): boolean {
  return activity.foreground && now - activity.receivedAt <= ACTIVITY_LEASE_MS &&
    now - activity.interactionAt <= INTERACTION_MS;
}
/** Which of a chat's events reach the owner's phones — the desktop's rule for
 * its chimes and Dock badge (`Chat::is_user_facing`, `AppState::attention_count`):
 * - `all`: a conversation the owner follows (a root session, a workspace's own chat);
 * - `input`: a session a workspace started — what it finished is its
 *   workspace's to report, only its questions are the owner's;
 * - `none`: hidden threads (work, routine, peer, routine-session and unknown
 *   kinds) and memory passes — nothing on any device would show or clear them.
 * Archived, deleted and project-less chats are the callers' own checks. */
export type ChatAttention = "all" | "input" | "none";
export function chatAttention(fields: Record<string, unknown>): ChatAttention {
  const present = (value: unknown) => value !== undefined && value !== null;
  if (present(fields.startedBy)) return "input";
  if (present(fields.memory)) return "none";
  const bot = fields.bot;
  if (!present(bot)) return "all";
  if (typeof bot !== "object" || Array.isArray(bot)) return "none";
  // `BotChat`: a missing origin is the owner, a missing thread is `main`.
  const { origin, thread } = bot as Record<string, unknown>;
  const owner = !present(origin) || origin === "owner";
  const main = !present(thread) ||
    (typeof thread === "object" && !Array.isArray(thread) && (thread as Record<string, unknown>).kind === "main");
  return owner && main ? "all" : "none";
}
/** The workspace (bot id) a chat's marker names, whatever thread it is. */
export function botIdOf(fields: Record<string, unknown>): string | undefined {
  const bot = fields.bot;
  if (!bot || typeof bot !== "object" || Array.isArray(bot)) return undefined;
  const id = (bot as Record<string, unknown>).botId;
  return typeof id === "string" && ID_RE.test(id) ? id : undefined;
}
export interface AskingThreadInfo {
  botId: string;
  role: "plan" | "routine";
  workId?: string;
  routineId?: string;
}
/** Metadata for a hidden thread whose questions wait in its workspace's Needs
 * you: a plan's work thread, a routine's thread or a project routine's session. */
export function askingThreadInfo(fields: Record<string, unknown>): AskingThreadInfo | undefined {
  const present = (value: unknown) => value !== undefined && value !== null;
  if (present(fields.startedBy) || present(fields.memory)) return undefined;
  const botId = botIdOf(fields);
  if (!botId) return undefined;
  const { origin, thread } = fields.bot as Record<string, unknown>;
  if (present(origin) && origin !== "owner" && origin !== "routine") return undefined;
  if (!thread || typeof thread !== "object" || Array.isArray(thread)) return undefined;
  const t = thread as Record<string, unknown>;
  if (t.kind === "work") {
    const workId = typeof t.workId === "string" && ID_RE.test(t.workId) ? t.workId : undefined;
    return { botId, role: "plan", ...(workId ? { workId } : {}) };
  }
  if (t.kind === "routine" || t.kind === "routineSession") {
    const routineId = typeof t.routineId === "string" && ID_RE.test(t.routineId) ? t.routineId : undefined;
    return { botId, role: "routine", ...(routineId ? { routineId } : {}) };
  }
  return undefined;
}
/** The workspace a hidden thread's questions belong to: a plan's work
 * thread, a routine's thread or a project routine's session, whose questions
 * wait in that workspace's Needs you. Peer threads, threads from a newer
 * engine, memory passes and sessions a workspace started (those notify as
 * themselves) are not. */
export function askingThreadOf(fields: Record<string, unknown>): string | undefined {
  return askingThreadInfo(fields)?.botId;
}
/** Sanitized open question on a session row or a host's event report
 * (`Session.asking`, docs/design/plan-asks.md §6, docs/design/notifications.md).
 * NEVER stores or forwards `goal.objective`, `goal.reason`, or `askedBy`. */
export interface Question {
  requestId: string;
  fromChatId?: string;
  permission?: PermissionPromptKind;
  tone?: PermissionTone;
  isGoal?: boolean;
}
export function questionOf(value: unknown): Question | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const raw = value as Record<string, unknown>;
  const { requestId, fromChatId, permission, tone } = raw;
  if (typeof requestId !== "string" || !requestId || requestId.length > 256) return undefined;
  const out: Question = { requestId };
  if (typeof fromChatId === "string" && ID_RE.test(fromChatId)) out.fromChatId = fromChatId;
  if (permission === "escalate" || permission === "access" || permission === "network" || permission === "tool") {
    out.permission = permission;
  }
  if (tone === "neutral" || tone === "warning") out.tone = tone;
  if (requestId.startsWith(GOAL_ASK_PREFIX) || raw.isGoal === true || Boolean(raw.goal)) {
    out.isGoal = true;
  }
  return out;
}
/** A session's status as notices read it: an open question is awaiting
 * input whatever the status says (a run that died under it leaves the row
 * idle; view.rs `effective_indicator`). Rows of old hosts: their status. */
export function askingStatus(status: unknown, question: Question | undefined): unknown {
  return question ? "awaitingInput" : status;
}
/** The workspace (and optional plan id) that started this chat (`startedBy`). */
export function startedByInfo(fields: Record<string, unknown>): { botId: string; workId?: string } | undefined {
  const by = fields.startedBy;
  if (!by || typeof by !== "object" || Array.isArray(by)) return undefined;
  const record = by as Record<string, unknown>;
  const id = record.botId;
  if (typeof id !== "string" || !ID_RE.test(id)) return undefined;
  const workId = typeof record.workId === "string" && ID_RE.test(record.workId) ? record.workId : undefined;
  return workId ? { botId: id, workId } : { botId: id };
}
/** The workspace whose plan started this chat (`startedBy`), if any. */
export function startedByOf(fields: Record<string, unknown>): string | undefined {
  return startedByInfo(fields)?.botId;
}
/** How many chats up a subagent's question is looked for (plan_asks.rs
 * `MAX_CHILD_DEPTH`). */
export const MAX_CHILD_DEPTH = 8;
/** Does this record row wait on its owner (`BotWork::awaiting_approval`,
 * `BotApproval::awaiting`, `BotExchange::awaiting_review`)? Missing fields
 * read as the Rust defaults: a work row's `state` is `proposed`, an
 * approval's `pending`. */
export function needsOwner(rowKind: string, fields: Record<string, unknown>): boolean {
  const absent = (value: unknown) => value === undefined || value === null;
  switch (NEEDS_RECORD_KINDS[rowKind]) {
    case "plan": return (absent(fields.state) || fields.state === "proposed") && absent(fields.decision);
    case "approval": return (absent(fields.state) || fields.state === "pending") && absent(fields.decision);
    case "review": return fields.direction === "incoming" && fields.state === "awaitingReview" && absent(fields.review);
    default: return false;
  }
}
/** When a record item was created, on its host's clock. */
export function needsStamp(rowKind: string, fields: Record<string, unknown>): number | undefined {
  const stamp = NEEDS_RECORD_KINDS[rowKind] === "review" ? fields.askedAt : fields.createdAt;
  return typeof stamp === "number" ? stamp : undefined;
}
/** Terminal `botWork` state that produces a notification outcome (`done` /
 * `failed` / `stopped`). `cancelled` is terminal but silent. */
export function workOutcomeOf(state: unknown): Exclude<NotificationWorkOutcome, "proposed"> | undefined {
  return state === "done" || state === "failed" || state === "stopped" ? state : undefined;
}
export function isTerminalWorkState(state: unknown): boolean {
  return state === "done" || state === "failed" || state === "stopped" || state === "cancelled";
}
/** Extract the schedule kind of a `botRoutines` row (default `"daily"`). */
export function routineScheduleKindOf(value: unknown): NotificationScheduleKind {
  if (value && typeof value === "object" && !Array.isArray(value)) {
    const kind = (value as Record<string, unknown>).kind;
    if (kind === "once" || kind === "daily" || kind === "interval" || kind === "manual") return kind;
  }
  return "daily";
}
export interface RoutineRunInfo {
  at: number;
  endedAt?: number;
  outcome: string;
}
/** Extract the non-text run metadata from `botRoutines.lastRun`. */
export function routineRunOf(value: unknown): RoutineRunInfo | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const v = value as Record<string, unknown>;
  if (typeof v.at !== "number" || !Number.isFinite(v.at) || typeof v.outcome !== "string") return undefined;
  const endedAt = typeof v.endedAt === "number" && Number.isFinite(v.endedAt) ? v.endedAt : undefined;
  return endedAt === undefined ? { at: v.at, outcome: v.outcome } : { at: v.at, endedAt, outcome: v.outcome };
}

// ── Phase 1 unified notification semantics (protocol/vectors/notification-semantics-v1.json) ──

const EVENT_META: Readonly<Record<NotificationEventKind, { legacyKind: NoticeKind; label: string; defaultSource: NotificationSourceKind }>> = {
  permission_warning: { legacyKind: "input", label: "High-risk approval needed", defaultSource: "session" },
  permission_command: { legacyKind: "input", label: "Command approval needed", defaultSource: "session" },
  permission_access: { legacyKind: "input", label: "File access approval needed", defaultSource: "session" },
  permission_network: { legacyKind: "input", label: "Network approval needed", defaultSource: "session" },
  permission_tool: { legacyKind: "input", label: "Tool approval needed", defaultSource: "session" },
  question: { legacyKind: "input", label: "Question waiting", defaultSource: "session" },
  goal_blocked: { legacyKind: "input", label: "Goal blocked", defaultSource: "session" },
  plan_proposed: { legacyKind: "input", label: "Plan awaiting approval", defaultSource: "plan" },
  bot_approval: { legacyKind: "input", label: "Workspace approval needed", defaultSource: "topic" },
  peer_review: { legacyKind: "input", label: "Peer reply ready for review", defaultSource: "topic" },
  session_completed: { legacyKind: "completed", label: "Session finished", defaultSource: "session" },
  session_failed: { legacyKind: "failed", label: "Session failed", defaultSource: "session" },
  subagent_completed: { legacyKind: "completed", label: "Subagent finished", defaultSource: "subagent" },
  subagent_failed: { legacyKind: "failed", label: "Subagent failed", defaultSource: "subagent" },
  topic_replied: { legacyKind: "completed", label: "Workspace replied", defaultSource: "topic" },
  topic_failed: { legacyKind: "failed", label: "Workspace reply failed", defaultSource: "topic" },
  plan_completed: { legacyKind: "completed", label: "Plan completed", defaultSource: "plan" },
  plan_failed: { legacyKind: "failed", label: "Plan failed", defaultSource: "plan" },
  plan_stopped: { legacyKind: "completed", label: "Plan stopped", defaultSource: "plan" },
  reminder: { legacyKind: "completed", label: "Reminder", defaultSource: "routine" },
  routine_completed: { legacyKind: "completed", label: "Routine finished", defaultSource: "routine" },
  routine_failed: { legacyKind: "failed", label: "Routine failed", defaultSource: "routine" }
};

export function legacyKindOf(eventKind: NotificationEventKind): NoticeKind {
  return EVENT_META[eventKind].legacyKind;
}
export function eventKindLabel(eventKind: NotificationEventKind): string {
  return EVENT_META[eventKind].label;
}
export function defaultSourceKindOf(eventKind: NotificationEventKind): NotificationSourceKind {
  return EVENT_META[eventKind].defaultSource;
}
export function isWorkspaceSourceKind(sourceKind: NotificationSourceKind): boolean {
  return sourceKind === "topic" || sourceKind === "plan" || sourceKind === "routine";
}
export function isShortRunExempt(eventKind: NotificationEventKind): boolean {
  return legacyKindOf(eventKind) !== "completed" || eventKind === "reminder";
}

export interface NotificationAskMeta {
  requestId: string;
  permission?: PermissionPromptKind | null;
  tone?: PermissionTone | null;
  fromChatId?: string | null;
  hasGoal?: boolean;
  isGoal?: boolean;
}

export type NotificationTrigger =
  | { trigger: "session"; chatRole: NotificationSourceKind; outcome: NoticeKind; ask?: NotificationAskMeta | null }
  | { trigger: "plan"; workState: NotificationWorkOutcome }
  | { trigger: "approval"; hasWorkId?: boolean; fromRoutine?: boolean }
  | { trigger: "review" }
  | { trigger: "routine"; scheduleKind: NotificationScheduleKind; outcome: NotificationRoutineOutcome };

export interface ClassifiedNotification {
  eventKind: NotificationEventKind;
  sourceKind: NotificationSourceKind;
  legacyKind: NoticeKind;
  itemKind: NotificationItemKind | null;
}

export function classifyAsk(ask: NotificationAskMeta | Question | null | undefined): NotificationEventKind {
  if (!ask) return "question";
  if (ask.permission) {
    if (ask.tone === "warning") return "permission_warning";
    switch (ask.permission) {
      case "escalate": return "permission_command";
      case "access": return "permission_access";
      case "network": return "permission_network";
      case "tool": return "permission_tool";
    }
  }
  const hasGoal = ("isGoal" in ask && ask.isGoal === true) || ("hasGoal" in ask && ask.hasGoal === true);
  if (hasGoal || ask.requestId.startsWith(GOAL_ASK_PREFIX)) return "goal_blocked";
  return "question";
}

export function classifyNotification(trigger: NotificationTrigger): ClassifiedNotification {
  switch (trigger.trigger) {
    case "session": {
      const { chatRole, outcome, ask } = trigger;
      if (outcome === "input") {
        const eventKind = classifyAsk(ask);
        const mirroredSubagent = typeof ask?.fromChatId === "string" && ask.fromChatId.length > 0;
        const sourceKind: NotificationSourceKind =
          chatRole === "plan" || chatRole === "routine" || chatRole === "subagent"
            ? chatRole
            : mirroredSubagent ? "subagent" : chatRole;
        const itemKind: NotificationItemKind | null =
          chatRole === "plan" || chatRole === "routine" ? "asking" : null;
        return { eventKind, sourceKind, legacyKind: "input", itemKind };
      }
      if (outcome === "completed") {
        const eventKind: NotificationEventKind = {
          session: "session_completed",
          subagent: "subagent_completed",
          topic: "topic_replied",
          plan: "plan_completed",
          routine: "routine_completed"
        }[chatRole] as NotificationEventKind;
        return { eventKind, sourceKind: chatRole, legacyKind: "completed", itemKind: null };
      }
      const eventKind: NotificationEventKind = {
        session: "session_failed",
        subagent: "subagent_failed",
        topic: "topic_failed",
        plan: "plan_failed",
        routine: "routine_failed"
      }[chatRole] as NotificationEventKind;
      return { eventKind, sourceKind: chatRole, legacyKind: "failed", itemKind: null };
    }
    case "plan": {
      const eventKind: NotificationEventKind = {
        proposed: "plan_proposed",
        done: "plan_completed",
        failed: "plan_failed",
        stopped: "plan_stopped"
      }[trigger.workState] as NotificationEventKind;
      return { eventKind, sourceKind: "plan", legacyKind: legacyKindOf(eventKind), itemKind: "plan" };
    }
    case "approval": {
      const sourceKind: NotificationSourceKind = trigger.hasWorkId
        ? "plan"
        : trigger.fromRoutine ? "routine" : "topic";
      return { eventKind: "bot_approval", sourceKind, legacyKind: "input", itemKind: "approval" };
    }
    case "review":
      return { eventKind: "peer_review", sourceKind: "topic", legacyKind: "input", itemKind: "review" };
    case "routine": {
      const eventKind: NotificationEventKind = trigger.outcome === "failed"
        ? "routine_failed"
        : trigger.scheduleKind === "once" ? "reminder" : "routine_completed";
      return { eventKind, sourceKind: "routine", legacyKind: legacyKindOf(eventKind), itemKind: "routine" };
    }
  }
}

const WHITE_SPACE_RE = /^\p{White_Space}$/u;
const CONTROL_RE = /^\p{Cc}$/u;

/** Sanitize a plain `spaces.name` for APNs lock-screen titles (Scheme A).
 * Always returns `null` for workspace notices (`bots.name` is sealed in E2E). */
export function sanitizeProjectName(raw: string | null | undefined, workspace: boolean): string | null {
  if (workspace || typeof raw !== "string") return null;
  let cleaned = "";
  let prevSpace = true;
  for (const ch of raw) {
    if (WHITE_SPACE_RE.test(ch)) {
      if (!prevSpace) {
        cleaned += " ";
        prevSpace = true;
      }
    } else if (CONTROL_RE.test(ch)) {
      // Drop remaining Cc control chars without resetting prevSpace so
      // whitespace split by a control char still collapses to one space.
    } else {
      cleaned += ch;
      prevSpace = false;
    }
  }
  const trimmed = cleaned.replace(/ +$/, "");
  if (!trimmed) return null;
  const scalars = [...trimmed];
  if (scalars.length <= PROJECT_NAME_MAX_CHARS) return trimmed;
  const capped = scalars.slice(0, PROJECT_NAME_MAX_CHARS - 1).join("").replace(/ +$/, "");
  return `${capped}\u2026`;
}

export interface ApnsAlert {
  title: string;
  body: string;
  projectName: string | null;
}

const PERMISSION_BODIES: Readonly<Record<NotificationSourceKind, string>> = {
  session: "A session is waiting for your approval.",
  subagent: "A subagent is waiting for your approval.",
  topic: "A workspace topic is waiting for your approval.",
  plan: "A workspace plan is waiting for your approval.",
  routine: "A workspace routine is waiting for your approval."
};
const QUESTION_BODIES: Readonly<Record<NotificationSourceKind, string>> = {
  session: "A session has a question for you.",
  subagent: "A subagent has a question for you.",
  topic: "A workspace topic has a question for you.",
  plan: "A workspace plan has a question for you.",
  routine: "A workspace routine has a question for you."
};
const GOAL_BODIES: Readonly<Record<NotificationSourceKind, string>> = {
  session: "A session goal needs your help to continue.",
  subagent: "A subagent goal needs your help to continue.",
  topic: "A workspace goal needs your help to continue.",
  plan: "A plan goal needs your help to continue.",
  routine: "A routine goal needs your help to continue."
};
const LEGACY_LABELS: Readonly<Record<NoticeKind, string>> = {
  completed: "Task completed",
  failed: "Task failed",
  input: "Your input is needed"
};

function apnsBody(eventKind: NotificationEventKind, sourceKind: NotificationSourceKind): string {
  switch (eventKind) {
    case "permission_warning":
    case "permission_command":
    case "permission_access":
    case "permission_network":
    case "permission_tool":
      return PERMISSION_BODIES[sourceKind];
    case "question":
      return QUESTION_BODIES[sourceKind];
    case "goal_blocked":
      return GOAL_BODIES[sourceKind];
    case "plan_proposed":
      return "Open Cypher to review the proposed plan.";
    case "bot_approval":
      return "Open Cypher to review the approval request.";
    case "peer_review":
      return "Open Cypher to review the drafted peer reply.";
    case "session_completed":
    case "session_failed":
      return "Open Cypher to view the session.";
    case "subagent_completed":
    case "subagent_failed":
      return "Open Cypher to view the subagent.";
    case "topic_replied":
    case "topic_failed":
      return "Open Cypher to view the workspace.";
    case "plan_completed":
    case "plan_failed":
    case "plan_stopped":
      return "Open Cypher to view the plan.";
    case "reminder":
      return "Open Cypher to view your reminder.";
    case "routine_completed":
    case "routine_failed":
      return "Open Cypher to view the routine.";
  }
}

export function formatApnsAlert(
  kind: NoticeKind,
  eventKind: NotificationEventKind | null | undefined,
  sourceKind: NotificationSourceKind | null | undefined,
  workspace: boolean,
  rawProjectName: string | null | undefined
): ApnsAlert {
  const effectiveWorkspace = workspace ||
    (sourceKind != null && isWorkspaceSourceKind(sourceKind)) ||
    (eventKind != null && isWorkspaceSourceKind(defaultSourceKindOf(eventKind)));
  const projectName = sanitizeProjectName(rawProjectName, effectiveWorkspace);
  let label: string;
  let body: string;
  if (eventKind != null) {
    const source = sourceKind ?? defaultSourceKindOf(eventKind);
    label = eventKindLabel(eventKind);
    body = apnsBody(eventKind, source);
  } else {
    label = LEGACY_LABELS[kind];
    body = effectiveWorkspace ? "Open Cypher to view the workspace." : "Open Cypher to view the session.";
  }
  const title = projectName ? `${projectName}${TITLE_SEPARATOR}${label}` : label;
  return { title, body, projectName };
}

export interface NotificationGateInput {
  eventKind: NotificationEventKind;
  sourceKind: NotificationSourceKind;
  projectId: string;
  child?: boolean;
  standingRoutine?: boolean;
  durationMs?: number | null;
}
export interface NotificationGateDecision {
  allow: boolean;
  reason: NotificationDropReason | null;
}

/** Shared settings & routine/reminder policy (`protocol/vectors/notification-semantics-v1.json`). */
export function evaluateNotificationGate(
  input: NotificationGateInput,
  settings: Pick<NotificationSettings, "completed" | "failed" | "input" | "subagents" | "standingRoutines" | "mutedProjects">
): NotificationGateDecision {
  if (settings.mutedProjects.includes(input.projectId)) {
    return { allow: false, reason: "muted" };
  }
  if (input.eventKind === "reminder") {
    return { allow: true, reason: null };
  }
  const legacy = legacyKindOf(input.eventKind);
  if (input.eventKind === "routine_completed" && input.standingRoutine) {
    if (!settings.standingRoutines) {
      return { allow: false, reason: "standing_routines_disabled" };
    }
  } else if (!settings[legacy]) {
    return { allow: false, reason: "category_disabled" };
  }
  const isSubagentOutcome = legacy !== "input" && (
    Boolean(input.child) ||
    input.sourceKind === "subagent" ||
    input.eventKind === "subagent_completed" ||
    input.eventKind === "subagent_failed"
  );
  if (isSubagentOutcome && !settings.subagents) {
    return { allow: false, reason: "subagents_disabled" };
  }
  if (!isShortRunExempt(input.eventKind) &&
      typeof input.durationMs === "number" && Number.isFinite(input.durationMs) &&
      input.durationMs < SHORT_RUN_MS) {
    return { allow: false, reason: "short_run" };
  }
  return { allow: true, reason: null };
}

/** Whether `notice` is allowed by the user's current notification settings. */
export function noticeAllowedBySettings(
  notice: Pick<Notice, "projectId" | "kind" | "child" | "eventKind" | "sourceKind" | "standingRoutine">,
  settings: NotificationSettings
): boolean {
  if (notice.eventKind) {
    return evaluateNotificationGate({
      eventKind: notice.eventKind,
      sourceKind: notice.sourceKind ?? defaultSourceKindOf(notice.eventKind),
      projectId: notice.projectId,
      child: notice.child,
      standingRoutine: Boolean(notice.standingRoutine),
      durationMs: null
    }, settings).allow;
  }
  if (settings.mutedProjects.includes(notice.projectId)) return false;
  if (!settings[notice.kind]) return false;
  if (notice.child && notice.kind !== "input" && !settings.subagents) return false;
  return true;
}

/** The stricter of a chat's and its parent's attention: a subagent of a
 * hidden thread is hidden too. */
export function narrower(a: ChatAttention, b: ChatAttention): ChatAttention {
  return a === "none" || b === "none" ? "none" : a === "input" || b === "input" ? "input" : "all";
}
export function attends(attention: ChatAttention, kind: NoticeKind): boolean {
  return attention === "all" || (attention === "input" && kind === "input");
}
export function iosViewingChat(chatId: string, activities: Activity[], now: number): boolean {
  return activities.some(a => a.platform === "ios" && a.chatId === chatId && active(a, now));
}
export function notificationDecision(
  notice: Notice, settings: NotificationSettings, activities: Activity[], now: number
): "send" | "drop" | "defer" {
  if (now >= notice.expires || !noticeAllowedBySettings(notice, settings)) return "drop";
  // Opening the session counts as reading it; loading/scroll position is not
  // part of this policy. A fresh foreground viewer can also see events that
  // arrive while it stays on the page. Historical or background views cannot
  // suppress a later run.
  if (iosViewingChat(notice.chatId, activities, now)) return "drop";
  return "send";
}
export function noticeText(kind: NoticeKind, workspace = false): { title: string; body: string } {
  const { title, body } = formatApnsAlert(kind, undefined, undefined, workspace, undefined);
  return { title, body };
}
export const MAX_NOTIFICATION_BODY_BYTES = 16_384;
export async function readNotificationJSON(request: Request): Promise<unknown> {
  if (!request.body) throw new Error("missing body");
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  while (true) {
    const result = await reader.read();
    if (result.done) break;
    length += result.value.byteLength;
    if (length > MAX_NOTIFICATION_BODY_BYTES) { await reader.cancel(); throw new Error("body too large"); }
    chunks.push(result.value);
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
  return JSON.parse(new TextDecoder().decode(bytes));
}
export const notificationJSON = (value: unknown, status = 200): Response =>
  Response.json(value, { status, headers: { "cache-control": "no-store" } });
