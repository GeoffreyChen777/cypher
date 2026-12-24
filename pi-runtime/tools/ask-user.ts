/**
 * `ask_user`, Cypher's one definition for both runtimes (docs/design/commands.md §4). It
 * replaces the `pi-ask-user` 0.17.2 package (dropped from the Runtime with step 4) and the
 * Claude driver's private port of it: the model-facing registration — name, label,
 * description, prompt text, `exposure: "model-only"`, the whole parameter schema with its
 * TUI-only fields (`displayMode`, `singleSelectLayout`, `contextExpanded`, `overlayToggleKey`,
 * `commentToggleKey`), in the exact bytes pi-ask-user's TypeBox schema produced — and the
 * dialog flow a Cypher-hosted Pi ran (RPC mode: `ctx.ui.custom()` is undefined, so
 * pi-ask-user took its `select()`/`input()` fallback), ported line for line.
 *
 * Each stage is one dialog the engine turns into one `InputRequested` question: a select =
 * options + the freeform sentinel; a multi-select = an input listing the options under
 * "Options (select one or more):"; the optional comment = a second input; a batch asks each
 * question in turn, titled `(i/n) question`. The handler asks through `call.chat.dialogs()`:
 * Pi's `ctx.ui` (extensions/cypher-ask-user.ts), or the driver's `policyAsk` mapping
 * (claude-driver/claude-host.ts `dialogUi`). pi-ask-user's own run on Cypher's Pi is pinned by
 * tools/fixtures/pi-ask-user-0.17.2.json (tools/ask-user-fixture.mjs); both adapters are
 * tested against it (tools/ask-user.test.mjs).
 *
 * Not ported: the terminal UI (overlay, inline, split pane, Tern card, renderers) that a
 * Cypher-hosted Pi never showed, and the `ask:answered`/`ask:cancelled`/`herdr:blocked`
 * events nothing in Cypher listens to.
 */
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import type { CypherTool, ToolCall, ToolResult } from "./tool.ts";
import { sessionEnv } from "../session-context.ts";

/** What the handler needs from the chat: its dialogs, whether it has any, the agent dir of `ask-user.json`. */
export interface AskUserChat {
  /** The chat's two dialog methods for this call (Pi's `ctx.ui`; the driver's `policyAsk` mapping). */
  dialogs(toolUseId: string): DialogUi;
  /** Pi's `ctx.hasUI`; true when left out (the driver always has the owner's dialog). */
  hasUI?: boolean;
  /** Where `ask-user.json` is read; default `PI_CODING_AGENT_DIR`, else `~/.pi/agent` (pi-ask-user's rule). */
  agentDir?: string;
  /** Per-session environment overrides (`PI_ASK_USER_ALLOW_COMMENT`, `PI_CODING_AGENT_DIR`). */
  env?: NodeJS.ProcessEnv;
}

const OPTION_SCHEMA = {
  type: "object",
  required: ["title"],
  properties: {
    title: { type: "string", description: "Short title for this option" },
    description: { type: "string", description: "Longer description explaining this option" },
  },
};

/**
 * pi-ask-user 0.17.2's parameters as the JSON its TypeBox schema serialises to (key order
 * included: Pi sends these bytes to the model; tools/pi-registrations.staged.test.mjs compares).
 */
export const ASK_USER_PARAMETERS = {
  type: "object",
  properties: {
    question: { type: "string", description: "The question to ask the user. With questions, it is only an optional heading for the batch; put every actual question inside questions." },
    questions: {
      type: "array",
      items: {
        type: "object",
        required: ["question"],
        properties: {
          question: { type: "string", description: "One question in the batch" },
          context: { type: "string", description: "Relevant context to show with this question (summary of findings)" },
          options: { type: "array", items: OPTION_SCHEMA, description: "List of options for this question" },
          allowMultiple: { type: "boolean", description: "Allow selecting multiple options. Default: false" },
          allowFreeform: { type: "boolean", description: "Add a freeform text option. Default: true" },
        },
      },
      minItems: 2,
      maxItems: 4,
      description: "2-4 independent questions shown together, used instead of question. Set context, options, allowMultiple, and allowFreeform on each entry; the remaining parameters apply to the whole batch.",
    },
    context: { type: "string", description: "Relevant context to show before the question (summary of findings)" },
    options: { type: "array", items: OPTION_SCHEMA, description: "List of options for the user to choose from" },
    allowMultiple: { type: "boolean", description: "Allow selecting multiple options. Default: false" },
    allowFreeform: { type: "boolean", description: "Add a freeform text option. Default: true" },
    allowComment: {
      type: "boolean",
      description: "Collect an optional comment after selecting one or more options. Default: PI_ASK_USER_ALLOW_COMMENT env var or allowComment in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR) if set, otherwise false.",
    },
    displayMode: {
      type: "string",
      enum: ["overlay", "inline"],
      description: "UI rendering mode. 'overlay' shows a centered modal, 'inline' renders in-place. Default: PI_ASK_USER_DISPLAY_MODE env var, then displayMode in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR), otherwise 'overlay'. Omit to respect the user's configured preference.",
    },
    singleSelectLayout: {
      type: "string",
      enum: ["auto", "list"],
      description: "Single-select layout. 'auto' uses a details pane on wide terminals; 'list' always keeps descriptions below options. Default: PI_ASK_USER_SINGLE_SELECT_LAYOUT env var, then singleSelectLayout in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR), otherwise 'auto'.",
    },
    contextExpanded: {
      type: "boolean",
      description: "Start with oversized context expanded instead of collapsed behind a one-line summary. Default: PI_ASK_USER_CONTEXT_EXPANDED env var or contextExpanded in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR) if set, otherwise false.",
    },
    overlayToggleKey: {
      type: "string",
      description: "Shortcut for hiding/showing the overlay popup (overlay mode only), e.g. 'alt+o' or 'ctrl+shift+h'. Pass 'off' to disable. Default: PI_ASK_USER_OVERLAY_TOGGLE_KEY env var, then overlayToggleKey in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR), otherwise 'alt+o'.",
    },
    commentToggleKey: {
      type: "string",
      description: "Shortcut for toggling the optional comment/extra-context row when allowComment is true, e.g. 'ctrl+g'. Pass 'off' to disable. Default: PI_ASK_USER_COMMENT_TOGGLE_KEY env var, then commentToggleKey in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR), otherwise 'ctrl+g'.",
    },
    timeout: { type: "number", description: "Auto-dismiss after N milliseconds. Returns null (cancelled) when expired." },
  },
};

/** The model-facing text, pi-ask-user 0.17.2's verbatim. */
export const ASK_USER_DESCRIPTION =
  "Ask the user a question with optional multiple-choice answers. Use this to gather information interactively. Ask one focused question per call, or 2-4 independent questions together through questions. Before calling, gather context with tools (read/web/ref) and pass a short summary via the context field.";
export const ASK_USER_SNIPPET = "Ask the user one focused question (or 2-4 independent ones together) with optional multiple-choice answers to gather information interactively";
export const ASK_USER_GUIDELINES = [
  "Before calling ask_user, gather context with tools (read/web/ref) and pass a short summary via the context field.",
  "Use ask_user when the user's intent is ambiguous, when a decision requires explicit user input, or when multiple valid options exist.",
  "Ask one focused question per ask_user call by default.",
  "Use questions (2-4 entries) only for independent decisions whose prerequisites are already settled; ask anything that depends on another answer in a later ask_user call.",
  "With questions, put every question inside questions. A top-level question is only shown as the batch heading and is never asked or answered.",
  "Do not combine multiple numbered, multipart, or unrelated questions into one question's text.",
];

/** `ask_user` for both adapters. */
export function askUserTool(): CypherTool<AskParams, AskUserChat> {
  return {
    name: "ask_user",
    label: "Ask User",
    description: ASK_USER_DESCRIPTION,
    promptSnippet: ASK_USER_SNIPPET,
    promptGuidelines: ASK_USER_GUIDELINES,
    parameters: ASK_USER_PARAMETERS,
    // Asks the user, so only the model may call it; codemode scripts cannot open prompts.
    exposure: "model-only",
    // Pi: other calls of the same assistant turn wait until the user answers (pi-ask-user's
    // `executionMode`). On Claude the tool has no `readOnlyHint`, so it never runs in parallel.
    pi: { executionMode: "sequential" },
    async handler(args, call: ToolCall<AskUserChat>) {
      const chat = call.chat;
      return askUserDialogs(args ?? {}, chat.dialogs(call.toolUseId), call.signal, {
        hasUI: chat.hasUI ?? true,
        agentDir: chat.agentDir,
        env: chat.env,
        progress: call.progress,
      });
    },
  };
}

// ---- pi-ask-user 0.17.2's dialog flow (index.ts), ported ----------------------------------

export type QuestionOption = { title: string; description?: string };
type OptionInput = QuestionOption | string;
export type BatchQuestionInput = { question: string; context?: string; options?: OptionInput[]; allowMultiple?: boolean; allowFreeform?: boolean };
export type AskParams = {
  question?: string;
  questions?: BatchQuestionInput[];
  context?: string;
  options?: OptionInput[];
  allowMultiple?: boolean;
  allowFreeform?: boolean;
  allowComment?: boolean;
  timeout?: number;
  [key: string]: unknown;
};
export type AskResponse = { kind: "selection"; selections: string[]; comment?: string } | { kind: "freeform"; text: string };
type BatchQuestion = { question: string; context?: string; options: QuestionOption[]; allowMultiple: boolean; allowFreeform: boolean };
type BatchAnswer = { status: "answered"; response: AskResponse } | { status: "skipped" };
type DialogOptions = { signal?: AbortSignal; timeout?: number };

/** Pi's `ctx.ui.select` / `ctx.ui.input`: the chosen label / the typed text, undefined when cancelled. */
export interface DialogUi {
  select(title: string, options: string[], opts?: DialogOptions): Promise<string | undefined>;
  input(title: string, placeholder: string, opts?: DialogOptions): Promise<string | undefined>;
}

export const FREEFORM_SENTINEL = "✏️ Type custom response...";
const BATCH_MIN_QUESTIONS = 2;
const BATCH_MAX_QUESTIONS = 4;
const OPTION_TITLE_KEYS = ["title", "label", "text", "value", "name", "option"] as const;

function coerceOption(option: unknown): QuestionOption | null {
  if (typeof option === "string" || typeof option === "number" || typeof option === "boolean") {
    const title = String(option).trim();
    return title ? { title } : null;
  }
  if (option && typeof option === "object") {
    const record = option as Record<string, unknown>;
    for (const key of OPTION_TITLE_KEYS) {
      const value = record[key];
      if (typeof value === "string" && value.trim()) {
        const description = typeof record.description === "string" && record.description.trim() ? record.description : undefined;
        return description ? { title: value.trim(), description } : { title: value.trim() };
      }
    }
  }
  return null;
}

function formatOptionsForMessage(options: QuestionOption[]): string {
  return options.map((option, index) => `${index + 1}. ${option.title}${option.description ? ` — ${option.description}` : ""}`).join("\n");
}

function normalizeOptionalComment(text: string | null | undefined): string | undefined {
  const trimmed = text?.trim();
  return trimmed ? trimmed : undefined;
}

function createFreeformResponse(text: string | null | undefined): AskResponse | null {
  const trimmed = text?.trim();
  return trimmed ? { kind: "freeform", text: trimmed } : null;
}

function createSelectionResponse(selections: string[], comment?: string | null): AskResponse | null {
  const normalized = selections.map((selection) => selection.trim()).filter(Boolean);
  if (normalized.length === 0) return null;
  const note = normalizeOptionalComment(comment);
  return note ? { kind: "selection", selections: normalized, comment: note } : { kind: "selection", selections: normalized };
}

export function formatResponseSummary(response: AskResponse): string {
  if (response.kind === "freeform") return response.text;
  const selections = response.selections.join(", ");
  return response.comment ? `${selections} — ${response.comment}` : selections;
}

function buildCommentPrompt(prompt: string, selections: string[]): string {
  const label = selections.length === 1 ? "Selected option" : "Selected options";
  return `${prompt}\n\n${label}:\n${selections.map((selection) => `- ${selection}`).join("\n")}`;
}

function parseDialogSelections(input: string): string[] {
  return input
    .split(",")
    .map((selection) => selection.trim())
    .filter(Boolean);
}

const isCancelledInput = (value: unknown): value is null | undefined => value === null || value === undefined;

function dialogStageOptions(dialogOpts: DialogOptions | undefined, deadline: number | undefined): DialogOptions | undefined | null {
  if (deadline === undefined) return dialogOpts;
  const remaining = deadline - Date.now();
  return remaining > 0 ? { ...dialogOpts, timeout: remaining } : null;
}

async function askViaDialogs(ui: DialogUi, question: string, context: string | undefined, options: QuestionOption[], allowMultiple: boolean, allowFreeform: boolean, allowComment: boolean, dialogOpts?: DialogOptions, deadline?: number): Promise<AskResponse | null> {
  if (dialogOpts?.signal?.aborted) return null;
  const prompt = context ? `${question}\n\nContext:\n${context}` : question;
  if (allowMultiple) {
    const selectionOpts = dialogStageOptions(dialogOpts, deadline);
    if (selectionOpts === null) return null;
    const raw = await ui.input(`${prompt}\n\nOptions (select one or more):\n${formatOptionsForMessage(options)}`, "Type your selection(s)...", selectionOpts);
    if (dialogOpts?.signal?.aborted || isCancelledInput(raw)) return null;
    const selections = parseDialogSelections(raw);
    if (selections.length === 0) return null;
    if (!allowComment) return createSelectionResponse(selections);
    const commentOpts = dialogStageOptions(dialogOpts, deadline);
    if (commentOpts === null) return null;
    const comment = await ui.input(buildCommentPrompt(prompt, selections), "Optional comment (press Enter to skip)...", commentOpts);
    if (dialogOpts?.signal?.aborted || isCancelledInput(comment)) return null;
    return createSelectionResponse(selections, comment);
  }
  const selectOptions = options.map((option) => option.title);
  if (allowFreeform) selectOptions.push(FREEFORM_SENTINEL);
  const selectOpts = dialogStageOptions(dialogOpts, deadline);
  if (selectOpts === null) return null;
  const selected = await ui.select(prompt, selectOptions, selectOpts);
  if (dialogOpts?.signal?.aborted || isCancelledInput(selected)) return null;
  if (selected === FREEFORM_SENTINEL) {
    const answerOpts = dialogStageOptions(dialogOpts, deadline);
    if (answerOpts === null) return null;
    const answer = await ui.input(prompt, "Type your answer...", answerOpts);
    if (dialogOpts?.signal?.aborted || isCancelledInput(answer)) return null;
    return createFreeformResponse(answer);
  }
  if (!allowComment) return createSelectionResponse([selected]);
  const commentOpts = dialogStageOptions(dialogOpts, deadline);
  if (commentOpts === null) return null;
  const comment = await ui.input(buildCommentPrompt(prompt, [selected]), "Optional comment (press Enter to skip)...", commentOpts);
  if (dialogOpts?.signal?.aborted || isCancelledInput(comment)) return null;
  return createSelectionResponse([selected], comment);
}

async function askBatchViaDialogs(ui: DialogUi, questions: BatchQuestion[], allowComment: boolean, signal: AbortSignal | undefined, deadline: number | undefined, heading?: string): Promise<BatchAnswer[] | null> {
  const dialogOpts = signal ? { signal } : undefined;
  const answers: BatchAnswer[] = [];
  for (const [index, entry] of questions.entries()) {
    if (signal?.aborted) return null;
    const title = `${heading ? `${heading}\n` : ""}(${index + 1}/${questions.length}) ${entry.question}`;
    let response: AskResponse | null;
    if (entry.options.length === 0) {
      const prompt = entry.context ? `${title}\n\nContext:\n${entry.context}` : title;
      const answerOpts = dialogStageOptions(dialogOpts, deadline);
      if (answerOpts === null) return null;
      const answer = await ui.input(prompt, "Type your answer...", answerOpts);
      response = signal?.aborted ? null : createFreeformResponse(answer);
    } else {
      response = await askViaDialogs(ui, title, entry.context, entry.options, entry.allowMultiple, entry.allowFreeform, allowComment, dialogOpts, deadline);
    }
    if (!response) return null;
    answers.push({ status: "answered", response });
  }
  return answers;
}

function normalizeBatchQuestions(params: AskParams): BatchQuestion[] {
  const { questions } = params;
  if (!Array.isArray(questions)) throw new Error(`questions must be an array of ${BATCH_MIN_QUESTIONS}-${BATCH_MAX_QUESTIONS} question objects.`);
  if (questions.length < BATCH_MIN_QUESTIONS) throw new Error(`questions needs ${BATCH_MIN_QUESTIONS}-${BATCH_MAX_QUESTIONS} entries but got ${questions.length}. To ask one question, use question instead.`);
  if (questions.length > BATCH_MAX_QUESTIONS) throw new Error(`questions accepts at most ${BATCH_MAX_QUESTIONS} entries but got ${questions.length}. Ask the rest in a later ask_user call.`);
  const seen = new Set<string>();
  return questions.map((entry, index) => {
    const label = `questions[${index}]`;
    const question = typeof entry?.question === "string" ? entry.question.trim() : "";
    if (!question) throw new Error(`${label}.question must be a non-empty string.`);
    const key = question.toLowerCase();
    if (seen.has(key)) throw new Error(`${label} repeats the question "${question}". Each question in a batch must be distinct.`);
    seen.add(key);
    const rawOptions = entry.options ?? [];
    if (!Array.isArray(rawOptions)) throw new Error(`${label}.options must be an array.`);
    const options = rawOptions.map(coerceOption).filter((option): option is QuestionOption => option !== null);
    if (rawOptions.length > 0 && options.length === 0) {
      throw new Error(`All ${rawOptions.length} option(s) in ${label} were malformed, so nothing could be shown to the user. Each option must be a plain string or an object like { "title": "Short label", "description": "Optional detail" }. Call ask_user again with corrected options.`);
    }
    return { question, context: typeof entry.context === "string" ? entry.context.trim() || undefined : undefined, options, allowMultiple: entry.allowMultiple ?? false, allowFreeform: entry.allowFreeform ?? true };
  });
}

/** pi-ask-user's `batchHeading`: the top-level question of a batch, when it says something. */
function batchHeading(params: AskParams): string | undefined {
  const heading = typeof params.question === "string" ? params.question.trim() : "";
  return heading || undefined;
}

function formatBatchAnswers(heading: string | undefined, questions: { question: string }[], answers: BatchAnswer[]): string {
  const lines = questions.map((subject, index) => {
    const answer = answers[index]!;
    return `${index + 1}. ${subject.question} → ${answer.status === "answered" ? formatResponseSummary(answer.response) : "(skipped)"}`;
  });
  const answered = answers.filter((answer) => answer.status === "answered").length;
  return [...(heading ? [heading] : []), `User answered ${answered} of ${questions.length} questions:`, ...lines].join("\n");
}

function formatBatchForMessage(questions: BatchQuestion[], allowComment: boolean, heading?: string): string {
  const blocks = questions.map((entry, index) => {
    const lines = [`${index + 1}. ${entry.question}`];
    if (entry.context) lines.push(`   Context: ${entry.context.replace(/\n/g, "\n   ")}`);
    if (entry.options.length > 0) {
      lines.push(`   Options${entry.allowMultiple ? " (choose one or more)" : ""}:`);
      lines.push(...formatOptionsForMessage(entry.options).split("\n").map((line) => `   ${line}`));
      if (entry.allowFreeform) lines.push("   You can also answer freely.");
    }
    return lines.join("\n");
  });
  const commentHint = allowComment ? "\n\nAfter choosing an option, you may add an optional comment." : "";
  const intro = heading ? `\n\n${heading}` : "";
  return `Ask requires interactive mode. Please answer these questions:${intro}\n\n${blocks.join("\n\n")}${commentHint}`;
}

// ---- pi-ask-user's preferences (settings.ts, `resolvePromptSettings`): only `allowComment` acts here ----

function parseBooleanPreference(value: string | undefined): boolean | undefined {
  if (value === undefined) return undefined;
  switch (value.trim().toLowerCase()) {
    case "1":
    case "true":
    case "yes":
    case "on":
      return true;
    case "0":
    case "false":
    case "no":
    case "off":
      return false;
    default:
      return undefined;
  }
}

/** `<agent dir>/ask-user.json`'s `allowComment`: missing file → none; unreadable or invalid JSON → throws with the path (pi-ask-user's rule). */
function settingsAllowComment(agentDir: string): boolean | undefined {
  const filePath = join(agentDir, "ask-user.json");
  let raw: string;
  try {
    raw = readFileSync(filePath, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return undefined;
    throw new Error(`Failed to read ask-user settings at ${filePath}: ${error instanceof Error ? error.message : String(error)}`);
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(`Failed to parse ask-user settings at ${filePath}: ${error instanceof Error ? error.message : String(error)}`);
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return undefined;
  const value = (parsed as Record<string, unknown>).allowComment;
  return typeof value === "boolean" ? value : undefined;
}

/** The `allowComment` preference: the call's, else PI_ASK_USER_ALLOW_COMMENT, else `ask-user.json`, else off. */
export function allowCommentPreference(param: unknown, env: NodeJS.ProcessEnv = sessionEnv(), agentDir?: string): boolean {
  if (typeof param === "boolean") return param;
  const fromEnv = parseBooleanPreference(env.PI_ASK_USER_ALLOW_COMMENT);
  if (fromEnv !== undefined) return fromEnv;
  const dir = agentDir ?? (env.PI_CODING_AGENT_DIR?.trim() || join(homedir(), ".pi", "agent"));
  return settingsAllowComment(dir) ?? false;
}

export interface AskOptions {
  /** Pi's `ctx.hasUI`: without one the question goes back to the model as text (an error result). */
  hasUI?: boolean;
  agentDir?: string;
  env?: NodeJS.ProcessEnv;
  /** Pi's `onUpdate`: "Waiting for user input..." while a question with options is open. */
  progress?: (update: ToolResult) => void;
}

const WAITING = "Waiting for user input...";

/**
 * pi-ask-user's `execute` on a Cypher-hosted Pi (RPC dialogs): the single question or the
 * batch through `ui`, its progress update, and the result (or error) the model reads.
 */
export async function askUserDialogs(params: AskParams, ui: DialogUi, signal: AbortSignal | undefined, options: AskOptions = {}): Promise<ToolResult> {
  const text = (value: string, details: unknown): ToolResult => ({ content: [{ type: "text", text: value }], details });
  const hasUI = options.hasUI ?? true;
  const allowComment = () => allowCommentPreference(params.allowComment, options.env ?? sessionEnv(), options.agentDir);
  if (params.questions != null) {
    if (signal?.aborted) return text("Cancelled", { kind: "batch", questions: [], answers: [], cancelled: true });
    const questions = normalizeBatchQuestions(params);
    const heading = batchHeading(params);
    const comment = allowComment();
    const subjects = questions.map(({ question, context, options }) => ({ question, context, options }));
    const details = (answers: BatchAnswer[], cancelled: boolean) => ({ kind: "batch", ...(heading ? { heading } : {}), questions: subjects, answers, cancelled });
    if (!hasUI) throw new Error(formatBatchForMessage(questions, comment, heading));
    options.progress?.(text(WAITING, details([], false)));
    const deadline = params.timeout && params.timeout > 0 ? Date.now() + params.timeout : undefined;
    const batch = new AbortController();
    const forward = () => batch.abort();
    signal?.addEventListener("abort", forward, { once: true });
    if (signal?.aborted) batch.abort();
    const timer = deadline === undefined ? undefined : setTimeout(() => batch.abort(), params.timeout);
    let answers: BatchAnswer[] | null;
    try {
      answers = batch.signal.aborted ? null : await askBatchViaDialogs(ui, questions, comment, batch.signal, deadline, heading);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      signal?.removeEventListener("abort", forward);
    }
    if (batch.signal.aborted || answers === null) return text("User cancelled the questions", details([], true));
    return text(formatBatchAnswers(heading, subjects, answers), details(answers, false));
  }
  if (signal?.aborted) return text("Cancelled", { question: params.question, options: [], response: null, cancelled: true });
  if (typeof params.question !== "string") throw new Error("ask_user needs question (one focused question) or questions (2-4 independent questions).");
  const question = params.question;
  const { context, options: rawOptions = [], allowMultiple = false, allowFreeform = true, timeout } = params;
  const comment = allowComment();
  const choices = rawOptions.map(coerceOption).filter((option): option is QuestionOption => option !== null);
  const normalizedContext = context?.trim() || undefined;
  const dialogOpts = signal ? (timeout ? { signal, timeout } : { signal }) : timeout ? { timeout } : undefined;
  if (rawOptions.length > 0 && choices.length === 0) {
    throw new Error(`All ${rawOptions.length} option(s) were malformed, so nothing could be shown to the user. Each option must be a plain string or an object like { "title": "Short label", "description": "Optional detail" }. Call ask_user again with corrected options.`);
  }
  if (!hasUI) {
    const optionText = choices.length > 0 ? `\n\nOptions:\n${formatOptionsForMessage(choices)}` : "";
    const freeformHint = allowFreeform ? "\n\nYou can also answer freely." : "";
    const commentHint = comment ? "\n\nAfter choosing an option, you may add an optional comment." : "";
    const contextText = normalizedContext ? `\n\nContext:\n${normalizedContext}` : "";
    throw new Error(`Ask requires interactive mode. Please answer:\n\n${question}${contextText}${optionText}${freeformHint}${commentHint}`);
  }
  const cancelled = () => text("User cancelled the question", { question, context: normalizedContext, options: choices, response: null, cancelled: true });
  if (choices.length === 0) {
    const prompt = normalizedContext ? `${question}\n\nContext:\n${normalizedContext}` : question;
    const answer = await ui.input(prompt, "Type your answer...", dialogOpts);
    const response = signal?.aborted ? null : createFreeformResponse(answer);
    if (!response) return cancelled();
    return text(`User answered: ${formatResponseSummary(response)}`, { question, context: normalizedContext, options: choices, response, cancelled: false });
  }
  options.progress?.(text(WAITING, { question, context: normalizedContext, options: choices, response: null, cancelled: false }));
  const response = signal?.aborted ? null : await askViaDialogs(ui, question, normalizedContext, choices, allowMultiple, allowFreeform, comment, dialogOpts);
  if (signal?.aborted || response === null) return cancelled();
  return text(`User answered: ${formatResponseSummary(response)}`, { question, context: normalizedContext, options: choices, response, cancelled: false });
}
