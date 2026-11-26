/**
 * `ask_user` on the Claude runtime: the agent's own question to the owner, as a `policyAsk`
 * (the engine's request_input, as Pi's RPC dialog). The schema is pi-ask-user's single-question
 * form (question, context, options with title/description, allowMultiple, allowFreeform); its
 * batch form and comment stage are not offered here yet. pi-ask-user's own definition is a
 * TypeScript file inside node_modules, which Node does not strip, so it is not imported.
 */
import type { CypherTool } from "../tools/tool.ts";
import type { Question } from "./claude-host.ts";

type Args = { question?: string; context?: string; options?: { title: string; description?: string }[]; allowMultiple?: boolean; allowFreeform?: boolean };
export type AskChat = { ask(question: Question, toolUseId: string | null, signal: AbortSignal | undefined): Promise<string[] | undefined> };

const option = {
  type: "object",
  properties: {
    title: { type: "string", description: "Short title for this option" },
    description: { type: "string", description: "Longer description explaining this option" },
  },
  required: ["title"],
};

export function askUserTool(ask: AskChat["ask"]): CypherTool<Args, unknown> {
  return {
    name: "ask_user",
    label: "Ask user",
    description:
      "Ask the user a question with optional multiple-choice answers. Use this to gather information interactively, before high-stakes decisions, irreversible changes, or when requirements are ambiguous. Summarize what you found in `context`.",
    promptSnippet: "Ask the user a focused question (with options) when a decision is theirs",
    parameters: {
      type: "object",
      properties: {
        question: { type: "string", description: "The question to ask the user" },
        context: { type: "string", description: "Relevant context to show before the question (summary of findings)" },
        options: { type: "array", items: option, description: "List of options for the user to choose from" },
        allowMultiple: { type: "boolean", description: "Allow selecting multiple options. Default: false" },
        allowFreeform: { type: "boolean", description: "Add a freeform text option. Default: true" },
      },
      required: ["question"],
    },
    runtimes: ["claude"],
    async handler(args, { signal, toolUseId }) {
      const titles = (args.options ?? []).map((item) => item.title);
      const details = (args.options ?? []).filter((item) => item.description).map((item) => `- ${item.title}: ${item.description}`);
      const question = [args.question ?? "", args.context ? `\n${args.context}` : "", details.length ? `\n${details.join("\n")}` : ""].join("").trim();
      const labels = await ask({ id: "", header: args.question ?? "Question", question, options: titles, multiSelect: args.allowMultiple === true }, toolUseId || null, signal);
      if (!labels?.length) return { content: [{ type: "text", text: "The user cancelled the question without answering." }], details: { cancelled: true } };
      const known = labels.every((label) => titles.includes(label));
      const text = known ? `User selected: ${labels.join(", ")}` : `User answered: ${labels.join("\n")}`;
      return { content: [{ type: "text", text }], details: { answers: labels } };
    },
  };
}
