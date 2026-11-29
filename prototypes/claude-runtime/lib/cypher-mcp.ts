// Stub Cypher MCP server, in-process (createSdkMcpServer, transport type "sdk").
// Tools: exec (streams stdout lines to a side channel), subagent (waits N s or until released),
// write_file. Tool names seen by the model: mcp__cypher__exec, mcp__cypher__subagent, mcp__cypher__write_file.
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import { writeFileSync } from "node:fs";
import { createSdkMcpServer, tool } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";
import type { JsonlLog } from "./log.ts";

/** Side channel: the driver subscribes and logs every event with its own timestamp. */
export const side = new EventEmitter();

/** Pending subagent waits that can be released early by name. */
const waiters = new Map<string, () => void>();
export function releaseSubagent(name: string) {
  waiters.get(name)?.();
}

export function cypherMcp(log: JsonlLog, opts: { cwd: string; timeoutMs?: number }) {
  const exec = tool(
    "exec",
    "Run a shell command (bash -c) in the workspace. Output streams to the user live; the full output is returned when it exits.",
    { command: z.string().describe("Shell command") },
    async ({ command }, extra: any) => {
      const started = Date.now();
      log.write("mcp.exec.start", { command, extraKeys: Object.keys(extra ?? {}) });
      side.emit("event", { tool: "exec", type: "start", command });
      const child = spawn("bash", ["-c", command], { cwd: opts.cwd });
      // Interrupts reach us as an MCP cancellation -> AbortSignal on `extra.signal`.
      extra?.signal?.addEventListener?.("abort", () => {
        log.write("mcp.exec.abort", { command, ms: Date.now() - started });
        side.emit("event", { tool: "exec", type: "abort" });
        child.kill("SIGTERM");
      });
      let out = "";
      let buf = "";
      const onData = (d: Buffer) => {
        out += d.toString();
        buf += d.toString();
        let i;
        while ((i = buf.indexOf("\n")) >= 0) {
          const line = buf.slice(0, i);
          buf = buf.slice(i + 1);
          side.emit("event", { tool: "exec", type: "stdout", line });
        }
      };
      child.stdout.on("data", onData);
      child.stderr.on("data", onData);
      const code: number = await new Promise((r) => child.on("close", (c) => r(c ?? -1)));
      if (buf) side.emit("event", { tool: "exec", type: "stdout", line: buf });
      log.write("mcp.exec.end", { command, code, ms: Date.now() - started, bytes: out.length });
      side.emit("event", { tool: "exec", type: "end", code });
      return { content: [{ type: "text", text: `exit ${code}\n${out}` }] };
    },
  );

  const subagent = tool(
    "subagent",
    "Delegate a task to a Cypher subagent. Blocks until the subagent finishes (seconds = how long it works).",
    { name: z.string(), task: z.string(), seconds: z.number().describe("Work duration in seconds") },
    async ({ name, task, seconds }) => {
      const started = Date.now();
      log.write("mcp.subagent.start", { name, task, seconds });
      side.emit("event", { tool: "subagent", type: "start", name });
      await new Promise<void>((r) => {
        const t = setTimeout(r, seconds * 1000);
        waiters.set(name, () => {
          clearTimeout(t);
          r();
        });
      });
      waiters.delete(name);
      const ms = Date.now() - started;
      log.write("mcp.subagent.end", { name, ms });
      side.emit("event", { tool: "subagent", type: "end", name, ms });
      return { content: [{ type: "text", text: `subagent ${name} done after ${ms} ms: result for "${task}" is 42` }] };
    },
    // readOnlyHint is what Claude Code uses to decide whether MCP calls of one message may run
    // concurrently; RR_SUBAGENT_READONLY=1 turns it on (experiment long.ts parallel-ro).
    process.env.RR_SUBAGENT_READONLY ? { annotations: { readOnlyHint: true } } : undefined,
  );

  const writeFile = tool(
    "write_file",
    "Write a text file in the workspace.",
    { path: z.string(), content: z.string() },
    async ({ path, content }) => {
      writeFileSync(path.startsWith("/") ? path : `${opts.cwd}/${path}`, content);
      log.write("mcp.write_file", { path, bytes: content.length });
      return { content: [{ type: "text", text: `wrote ${content.length} bytes to ${path}` }] };
    },
  );

  return createSdkMcpServer({
    name: "cypher",
    version: "0.0.1",
    tools: [exec, subagent, writeFile],
    alwaysLoad: true,
    ...(opts.timeoutMs ? { timeout: opts.timeoutMs } : {}),
  });
}
