/**
 * Tool-less one-off completions on unmodified `agy -p` for an Antigravity chat's own permission
 * review (judge) and translation (when no other model is configured or `antigravity/<id>` is
 * selected). Scoped strictly to the owner's own Antigravity chats (never Pi/Claude chats, never
 * peer runs; docs/design/antigravity.md §0, docs/design/runtimes.md §15.18).
 *
 * Tool-less defense in depth:
 * 1. Runs in an isolated empty temp dir (`oneOffDir()`) with `--sandbox --disable-slash-commands`.
 * 2. Sets `CYPHER_AGY_SOCKET=deny` with empty bridge paths so Cypher's installed PreToolUse hook
 *    (`gate.sh`) fails closed immediately if the model ever attempts a tool call.
 * 3. Explicitly instructs the prompt not to call tools.
 */
import { spawn as nodeSpawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";

import { oneOffDir, oneOffEnv } from "../features/claude-one-off.ts";
import type { TranslationStream } from "../features/translation.ts";

/** The Antigravity provider id on the wire (protocol/vectors/helper-model-v1.json). */
export const ANTIGRAVITY_PROVIDER = "antigravity";

/** Token patterns excluded from helper/judge model picks (helper-model-v1.json `exclude`). */
const EXCLUDE_TOKENS = new Set(["compact", "internal"]);

/** Small-model preference for Antigravity (helper-model-v1.json `antigravity` row). */
const SMALL_PATTERNS = [["hydrogen"]];

/** Stay safely below Linux's 128 KiB single-argv `MAX_ARG_STRLEN` (and macOS's 1 MiB `ARG_MAX`). */
export const MAX_AGY_PROMPT_BYTES = 96 * 1024;

export interface AgyPrintOptions {
  /** Model id to pass to `agy --model`; omitted to use agy's default. */
  model?: string;
  /** Path to the unmodified `agy` binary (default: `"agy"`). */
  agyPath?: string;
  /** Print timeout in seconds passed to `--print-timeout` (default: 45). */
  timeoutSec?: number;
  /** Working directory (default: isolated `oneOffDir()`). */
  cwd?: string;
  /** Environment (default: `agyOneOffEnv()`). */
  env?: Record<string, string | undefined>;
  /** Process spawner for dependency injection in tests. */
  spawn?: (command: string, args: readonly string[], options: { cwd: string; env: NodeJS.ProcessEnv; stdio: ["ignore", "pipe", "pipe"] }) => ChildProcess;
}

export type ModelCandidate = string | readonly [string, string] | { id: string; label?: string };

const tokensOf = (text: string): string[] => text.toLowerCase().match(/[a-z0-9]+/g) ?? [];

function matchesContiguous(tokens: readonly string[], pattern: readonly string[]): boolean {
  if (pattern.length === 0 || pattern.length > tokens.length) return false;
  outer: for (let i = 0; i <= tokens.length - pattern.length; i++) {
    for (let j = 0; j < pattern.length; j++) {
      if (tokens[i + j] !== pattern[j]) continue outer;
    }
    return true;
  }
  return false;
}

/**
 * Pick the smallest Antigravity model for helper/judge calls from the session's announced models,
 * matching `protocol/vectors/helper-model-v1.json`: prefer a non-excluded `hydrogen` model, else
 * fall back to the chat's current model (or `undefined` to let `agy` use its default).
 */
export function pickAgyJudgeModel(candidates: Iterable<ModelCandidate>, current?: string): string | undefined {
  const normalized: { id: string; label: string }[] = [];
  for (const item of candidates) {
    if (typeof item === "string") {
      if (item) normalized.push({ id: item, label: item });
    } else if (Array.isArray(item)) {
      if (item[0]) normalized.push({ id: item[0], label: item[1] || item[0] });
    } else if (item && typeof item === "object" && "id" in item && item.id) {
      normalized.push({ id: item.id, label: item.label || item.id });
    }
  }
  for (const pattern of SMALL_PATTERNS) {
    for (const candidate of normalized) {
      const idTokens = tokensOf(candidate.id);
      const labelTokens = tokensOf(candidate.label);
      const all = [...idTokens, ...labelTokens];
      if (all.some((token) => EXCLUDE_TOKENS.has(token))) continue;
      if (matchesContiguous(idTokens, pattern) || matchesContiguous(labelTokens, pattern)) return candidate.id;
    }
  }
  return current?.trim() || undefined;
}

/** Env for a one-off `agy -p` completion: stripped of chat/parent vars and fail-closed on hooks. */
export function agyOneOffEnv(base?: Record<string, string | undefined>): Record<string, string | undefined> {
  const env: Record<string, string | undefined> = { ...(base ?? oneOffEnv()) };
  // Non-empty CYPHER_AGY_SOCKET makes gate.sh refuse any tool call instead of returning "allow".
  env.CYPHER_AGY_SOCKET = "deny";
  env.CYPHER_AGY_HOOK = "";
  env.CYPHER_AGY_NODE = "";
  delete env.CYPHER_CHAT_ID;
  delete env.CYPHER_ENGINE_SOCKET;
  delete env.CYPHER_AGY_SIDECAR_FILE;
  delete env.PI_SUBAGENT_AGENT;
  return env;
}

/** Combine system + user prompt into one `-p` argument bounded below `MAX_AGY_PROMPT_BYTES`. */
export function formatAgyPrompt(system: string, prompt: string, maxBytes = MAX_AGY_PROMPT_BYTES): string {
  const sys = system.trim();
  const guard = "IMPORTANT: Do not call any tools. Respond directly with your answer only.";
  const prefix = sys ? `${sys}\n\n---\n\n${guard}\n\n---\n\n` : `${guard}\n\n---\n\n`;
  const body = prompt.trim();
  const full = `${prefix}${body}`;
  if (Buffer.byteLength(full, "utf8") <= maxBytes) return full;
  const note = "\n…[truncated]\n";
  const prefixBytes = Buffer.byteLength(prefix, "utf8");
  const noteBytes = Buffer.byteLength(note, "utf8");
  const budget = Math.max(0, maxBytes - prefixBytes - noteBytes);
  if (budget === 0) return Buffer.from(full, "utf8").subarray(0, maxBytes).toString("utf8");
  const headBudget = Math.floor(budget * 0.7);
  const tailBudget = budget - headBudget;
  const buf = Buffer.from(body, "utf8");
  const head = buf.subarray(0, headBudget).toString("utf8");
  const tail = tailBudget > 0 ? buf.subarray(buf.length - tailBudget).toString("utf8") : "";
  return `${prefix}${head}${note}${tail}`;
}

/** Parse the JSON response written by `agy --output-format json -p …`. */
export function parseAgyPrintOutput(stdout: string): { status: string; response: string; error?: string } {
  const trimmed = stdout.trim();
  if (!trimmed) throw new Error("agy -p returned empty output.");
  let parsed: any;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    const lines = trimmed.split("\n");
    for (let i = lines.length - 1; i >= 0; i--) {
      const line = lines[i].trim();
      if (!line.startsWith("{")) continue;
      try {
        parsed = JSON.parse(line);
        break;
      } catch {
        // Keep scanning upward for the JSON envelope.
      }
    }
  }
  if (!parsed || typeof parsed !== "object") {
    throw new Error(`agy -p returned non-JSON output: ${trimmed.slice(0, 200)}`);
  }
  const status = String(parsed.status ?? "");
  const response = typeof parsed.response === "string" ? parsed.response : "";
  const error = typeof parsed.error === "string" ? parsed.error : typeof parsed.message === "string" ? parsed.message : undefined;
  return { status, response, ...(error ? { error } : {}) };
}

/**
 * Run one tool-less completion via unmodified `agy -p --output-format json`.
 * Returns `undefined` when aborted via `signal`.
 */
export async function agyPrintComplete(
  system: string,
  prompt: string,
  signal: AbortSignal | undefined,
  options: AgyPrintOptions = {},
): Promise<string | undefined> {
  if (signal?.aborted) return undefined;
  const agyPath = options.agyPath || "agy";
  const timeoutSec = options.timeoutSec ?? 45;
  const combined = formatAgyPrompt(system, prompt);
  const args = [
    ...(options.model ? ["--model", options.model] : []),
    "--effort",
    "low",
    "--output-format",
    "json",
    "--disable-slash-commands",
    "--sandbox",
    "--print-timeout",
    `${timeoutSec}s`,
    "-p",
    combined,
  ];
  const cwd = options.cwd ?? oneOffDir();
  const env = (options.env ?? agyOneOffEnv()) as NodeJS.ProcessEnv;
  const spawner = options.spawn ?? ((cmd, a, opts) => nodeSpawn(cmd, a as string[], opts));

  return new Promise<string | undefined>((resolve, reject) => {
    let child: ChildProcess;
    try {
      child = spawner(agyPath, args, { cwd, env, stdio: ["ignore", "pipe", "pipe"] });
    } catch (error) {
      reject(error);
      return;
    }
    let stdout = "";
    let stderr = "";
    let settled = false;
    let killTimer: NodeJS.Timeout | undefined;
    const cleanup = () => {
      if (killTimer) clearTimeout(killTimer);
      signal?.removeEventListener("abort", onAbort);
    };
    const onAbort = () => {
      if (settled) return;
      settled = true;
      cleanup();
      try {
        child.kill("SIGTERM");
      } catch {}
      killTimer = setTimeout(() => {
        try {
          child.kill("SIGKILL");
        } catch {}
      }, 1500);
      killTimer.unref?.();
      resolve(undefined);
    };
    if (signal?.aborted) {
      onAbort();
      return;
    }
    signal?.addEventListener("abort", onAbort, { once: true });

    child.stdout?.setEncoding("utf8");
    child.stdout?.on("data", (chunk: string) => (stdout += chunk));
    child.stderr?.setEncoding("utf8");
    child.stderr?.on("data", (chunk: string) => (stderr += chunk));

    child.on("error", (error) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error(`agy -p could not start: ${error.message}`));
    });
    child.on("close", (code, sig) => {
      if (settled) return;
      settled = true;
      cleanup();
      if (signal?.aborted) {
        resolve(undefined);
        return;
      }
      if (code !== 0) {
        const detail = stderr.trim() || stdout.trim() || (sig ? `signal ${sig}` : `exit ${code}`);
        reject(new Error(`agy -p failed (${detail.slice(0, 300)}).`));
        return;
      }
      try {
        const parsed = parseAgyPrintOutput(stdout);
        if (parsed.status !== "SUCCESS") {
          reject(new Error(`agy -p stopped with ${parsed.status || "error"}: ${parsed.error ?? "no response"}`));
          return;
        }
        if (!parsed.response.trim()) {
          reject(new Error("The reviewing model returned no text."));
          return;
        }
        resolve(parsed.response);
      } catch (error) {
        reject(error);
      }
    });
  });
}

/**
 * Wrap `agyPrintComplete` as a `TranslationStream` so `ChatTranslation` can also run against
 * `antigravity/<id>` models inside Antigravity chats.
 */
export function agyPrintStream(
  model: string | undefined,
  request: { systemPrompt: string; messages: Array<{ content: string }> },
  options: Omit<AgyPrintOptions, "model"> & { signal?: AbortSignal } = {},
): TranslationStream {
  const { signal, ...printOpts } = options;
  const prompt = request.messages.map((message) => message.content).join("\n\n");
  let outcome: { stopReason: string; errorMessage?: string; content: unknown } | undefined;
  async function* events() {
    try {
      const text = await agyPrintComplete(request.systemPrompt, prompt, signal, { ...printOpts, model });
      if (text === undefined || signal?.aborted) {
        outcome = { stopReason: "aborted", content: [] };
        throw new Error("aborted");
      }
      const content = [{ type: "text", text }];
      yield { type: "text_delta", partial: { content } };
      outcome = { stopReason: "stop", content };
    } catch (error) {
      if (signal?.aborted) {
        outcome = { stopReason: "aborted", content: [] };
        throw error;
      }
      outcome = { stopReason: "error", errorMessage: error instanceof Error ? error.message : String(error), content: [] };
    }
  }
  const iterator = events();
  let drained: Promise<void> | undefined;
  return {
    [Symbol.asyncIterator]: () => iterator,
    async result() {
      drained ??= (async () => {
        for await (const _ of { [Symbol.asyncIterator]: () => iterator }) {
          // drain
        }
      })();
      if (!outcome) await drained;
      return outcome!;
    },
  };
}
