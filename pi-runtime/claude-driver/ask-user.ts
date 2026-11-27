/**
 * `ask_user` on the Claude runtime: pi-ask-user 0.17.2's tool as the model sees it on Pi
 * (name, description, prompt text, the whole parameter schema with the `questions` batch and
 * `allowComment`), run through pi-ask-user's RPC dialog flow (tools/ask-user.ts
 * `askUserDialogs`). Each dialog stage leaves as one `policyAsk` carrying exactly the question
 * the Pi harness builds from Pi's `extension_ui_request` (crates/harness/src/pi/session/ui.rs
 * `bridge_ui_request`): `select` → header = the title, options; `input` → no options, header
 * "Optional comment" when the title lists the selected option(s), else "Your answer". So the
 * clients' dialog (and its comment stage) is the one they show for Pi.
 *
 * pi-ask-user's definition is TypeScript inside node_modules, which Node does not strip, so
 * it is not imported; the text below is its 0.17.2 definition, verbatim.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { askUserDialogs } from "../tools/ask-user.ts";
import type { AskParams, DialogUi } from "../tools/ask-user.ts";
import type { CypherTool } from "../tools/tool.ts";
import { permissionPrompt } from "./claude-host.ts";
import type { Question } from "./claude-host.ts";

export type AskChat = { ask(question: Question, toolUseId: string | null, signal: AbortSignal | undefined): Promise<string[] | undefined> };

const option = {
  type: "object",
  properties: {
    title: { type: "string", description: "Short title for this option" },
    description: { type: "string", description: "Longer description explaining this option" },
  },
  required: ["title"],
};

export const ASK_USER_PARAMETERS = {
  type: "object",
  properties: {
    question: { type: "string", description: "The question to ask the user. With questions, it is only an optional heading for the batch; put every actual question inside questions." },
    questions: {
      type: "array",
      minItems: 2,
      maxItems: 4,
      description: "2-4 independent questions shown together, used instead of question. Set context, options, allowMultiple, and allowFreeform on each entry; the remaining parameters apply to the whole batch.",
      items: {
        type: "object",
        properties: {
          question: { type: "string", description: "One question in the batch" },
          context: { type: "string", description: "Relevant context to show with this question (summary of findings)" },
          options: { type: "array", items: option, description: "List of options for this question" },
          allowMultiple: { type: "boolean", description: "Allow selecting multiple options. Default: false" },
          allowFreeform: { type: "boolean", description: "Add a freeform text option. Default: true" },
        },
        required: ["question"],
      },
    },
    context: { type: "string", description: "Relevant context to show before the question (summary of findings)" },
    options: { type: "array", items: option, description: "List of options for the user to choose from" },
    allowMultiple: { type: "boolean", description: "Allow selecting multiple options. Default: false" },
    allowFreeform: { type: "boolean", description: "Add a freeform text option. Default: true" },
    allowComment: {
      type: "boolean",
      description: "Collect an optional comment after selecting one or more options. Default: PI_ASK_USER_ALLOW_COMMENT env var or allowComment in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR) if set, otherwise false.",
    },
    displayMode: {
      anyOf: [{ const: "overlay" }, { const: "inline" }],
      description: "UI rendering mode. 'overlay' shows a centered modal, 'inline' renders in-place. Default: PI_ASK_USER_DISPLAY_MODE env var, then displayMode in ~/.pi/agent/ask-user.json (respecting PI_CODING_AGENT_DIR), otherwise 'overlay'. Omit to respect the user's configured preference.",
    },
    singleSelectLayout: {
      anyOf: [{ const: "auto" }, { const: "list" }],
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

/** pi-ask-user's `allowComment` preference: the call's, else PI_ASK_USER_ALLOW_COMMENT, else `<agentDir>/ask-user.json`, else off. */
export function allowCommentPreference(param: unknown, env: NodeJS.ProcessEnv = process.env, agentDir?: string): boolean {
  if (typeof param === "boolean") return param;
  const word = env.PI_ASK_USER_ALLOW_COMMENT?.trim().toLowerCase();
  if (word && ["1", "true", "yes", "on"].includes(word)) return true;
  if (word && ["0", "false", "no", "off"].includes(word)) return false;
  const dir = agentDir ?? env.PI_CODING_AGENT_DIR;
  if (dir) {
    try {
      const settings = JSON.parse(readFileSync(join(dir, "ask-user.json"), "utf8"));
      if (typeof settings?.allowComment === "boolean") return settings.allowComment;
    } catch {
      // No settings file (or an unreadable one): the default.
    }
  }
  return false;
}

/** Pi's dialog methods as the Pi harness turns them into one engine question each. */
export function dialogUi(ask: AskChat["ask"], toolUseId: string | null): DialogUi {
  const one = async (method: "select" | "input", title: string, options: string[], signal: AbortSignal | undefined, timeout: number | undefined): Promise<string | undefined> => {
    const { text, permission } = permissionPrompt(title);
    const header = method === "select" ? text : text.includes("Selected option:") || text.includes("Selected options:") ? "Optional comment" : "Your answer";
    // Pi resolves a dialog with a timeout to its default (cancelled) and the harness withdraws the question then.
    const signals = [signal, timeout && timeout > 0 ? AbortSignal.timeout(timeout) : undefined].filter((item): item is AbortSignal => Boolean(item));
    const labels = await ask({ id: "", header, question: text, options, multiSelect: false, ...(permission ? { permission } : {}) }, toolUseId, signals.length > 1 ? AbortSignal.any(signals) : signals[0]);
    const picked = labels?.[0];
    if (picked === undefined) return undefined;
    // A select has no empty option: an empty label cancels it; an input's empty text is a real answer (a skipped comment).
    return method === "select" && picked === "" ? undefined : picked;
  };
  return {
    select: (title, options, opts) => one("select", title, options, opts?.signal, opts?.timeout),
    input: (title, _placeholder, opts) => one("input", title, [], opts?.signal, opts?.timeout),
  };
}

export function askUserTool(ask: AskChat["ask"], options: { agentDir?: string } = {}): CypherTool<AskParams, unknown> {
  return {
    name: "ask_user",
    label: "Ask User",
    description:
      "Ask the user a question with optional multiple-choice answers. Use this to gather information interactively. Ask one focused question per call, or 2-4 independent questions together through questions. Before calling, gather context with tools (read/web/ref) and pass a short summary via the context field.",
    promptSnippet: "Ask the user one focused question (or 2-4 independent ones together) with optional multiple-choice answers to gather information interactively",
    promptGuidelines: [
      "Before calling ask_user, gather context with tools (read/web/ref) and pass a short summary via the context field.",
      "Use ask_user when the user's intent is ambiguous, when a decision requires explicit user input, or when multiple valid options exist.",
      "Ask one focused question per ask_user call by default.",
      "Use questions (2-4 entries) only for independent decisions whose prerequisites are already settled; ask anything that depends on another answer in a later ask_user call.",
      "With questions, put every question inside questions. A top-level question is only shown as the batch heading and is never asked or answered.",
      "Do not combine multiple numbered, multipart, or unrelated questions into one question's text.",
    ],
    parameters: ASK_USER_PARAMETERS,
    exposure: "model-only",
    runtimes: ["claude"],
    async handler(args, { signal, toolUseId }) {
      return askUserDialogs(args ?? {}, dialogUi(ask, toolUseId || null), signal, allowCommentPreference(args?.allowComment, process.env, options.agentDir));
    },
  } as CypherTool<AskParams, unknown>;
}
