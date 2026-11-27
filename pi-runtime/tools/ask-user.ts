/**
 * `ask_user` as a shared descriptor (docs/design/runtimes.md §6.1). On Pi the
 * tool stays pi-ask-user's own registration, untouched: its handler is a whole
 * dialog on Pi's `ctx.ui` (custom TUI, RPC fallback, comments), so wrapping it
 * would only re-plumb Pi into Pi. What the Claude runtime needs from it is
 * what the model sees — name, description, schema, prompt text, exposure —
 * taken here from pi-ask-user's own definition so the two cannot drift.
 *
 * `askViaDialogs` below is pi-ask-user 0.17.2's RPC/headless fallback (the
 * path a Cypher-hosted Pi takes: `ctx.ui.custom()` is undefined over RPC),
 * ported line for line: one question = a `select` (options + the freeform
 * sentinel) or, for multi-select, an `input` listing the options, then the
 * optional comment `input`; a batch asks each question in turn, titled
 * `(i/n) question`. The Claude driver runs it over a `DialogUi` whose
 * `select` / `input` leave as the same single-question requests the engine
 * gets from Pi's `extension_ui_request` (claude-driver/ask-user.ts), so the
 * clients' dialog sees exactly what it sees on Pi, and the model reads the
 * same result text. pi-ask-user's definition is TypeScript inside
 * node_modules, which Node does not strip, so it is ported, not imported.
 */
import { fromPiDefinition } from "./tool.ts";
import type { CypherTool, ToolResult } from "./tool.ts";

type PiDefinition = Parameters<typeof fromPiDefinition>[0] & { exposure?: "model-only" };

/** The descriptor for the `ask_user` definition pi-ask-user registers (`registered`). */
export function askUserTool(registered: PiDefinition): CypherTool<unknown, unknown> {
  return fromPiDefinition(registered, {
    ...(registered.exposure ? { exposure: registered.exposure } : {}),
    async handler() {
      // The Claude runtime offers its own (claude-driver/ask-user.ts: pi-ask-user's definition is TypeScript
      // inside node_modules, which Node does not strip, so the driver cannot load it to wrap it).
      throw new Error("ask_user is registered by pi-ask-user on Pi; the Claude runtime uses claude-driver/ask-user.ts.");
    },
  });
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

/**
 * pi-ask-user's `execute` on a host without the custom TUI (Cypher's RPC dialogs): the
 * single question or the batch through `ui`, and the result the model reads.
 * `allowComment` is the resolved preference (the call's, else the owner's setting).
 */
export async function askUserDialogs(params: AskParams, ui: DialogUi, signal: AbortSignal | undefined, allowComment: boolean): Promise<ToolResult> {
  const text = (value: string, details: unknown): ToolResult => ({ content: [{ type: "text", text: value }], details });
  if (params.questions != null) {
    if (signal?.aborted) return text("Cancelled", { kind: "batch", questions: [], answers: [], cancelled: true });
    const questions = normalizeBatchQuestions(params);
    const heading = batchHeading(params);
    const subjects = questions.map(({ question, context, options }) => ({ question, context, options }));
    const details = (answers: BatchAnswer[], cancelled: boolean) => ({ kind: "batch", ...(heading ? { heading } : {}), questions: subjects, answers, cancelled });
    const deadline = params.timeout && params.timeout > 0 ? Date.now() + params.timeout : undefined;
    const batch = new AbortController();
    const forward = () => batch.abort();
    signal?.addEventListener("abort", forward, { once: true });
    if (signal?.aborted) batch.abort();
    const timer = deadline === undefined ? undefined : setTimeout(() => batch.abort(), params.timeout);
    let answers: BatchAnswer[] | null;
    try {
      answers = await askBatchViaDialogs(ui, questions, allowComment, batch.signal, deadline, heading);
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
  const options = rawOptions.map(coerceOption).filter((option): option is QuestionOption => option !== null);
  const normalizedContext = context?.trim() || undefined;
  const dialogOpts = signal ? (timeout ? { signal, timeout } : { signal }) : timeout ? { timeout } : undefined;
  if (rawOptions.length > 0 && options.length === 0) {
    throw new Error(`All ${rawOptions.length} option(s) were malformed, so nothing could be shown to the user. Each option must be a plain string or an object like { "title": "Short label", "description": "Optional detail" }. Call ask_user again with corrected options.`);
  }
  const cancelled = () => text("User cancelled the question", { question, context: normalizedContext, options, response: null, cancelled: true });
  if (options.length === 0) {
    const prompt = normalizedContext ? `${question}\n\nContext:\n${normalizedContext}` : question;
    const answer = await ui.input(prompt, "Type your answer...", dialogOpts);
    const response = signal?.aborted ? null : createFreeformResponse(answer);
    if (!response) return cancelled();
    return text(`User answered: ${formatResponseSummary(response)}`, { question, context: normalizedContext, options, response, cancelled: false });
  }
  const response = await askViaDialogs(ui, question, normalizedContext, options, allowMultiple, allowFreeform, allowComment, dialogOpts);
  if (signal?.aborted || response === null) return cancelled();
  return text(`User answered: ${formatResponseSummary(response)}`, { question, context: normalizedContext, options, response, cancelled: false });
}
