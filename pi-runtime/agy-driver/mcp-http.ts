/**
 * In-process Streamable HTTP MCP server for Cypher's Antigravity driver (Step 2a of
 * agent-memory-opt): hosted directly inside `agy-driver` on `127.0.0.1:0` using Node's built-in
 * `node:http` (zero external dependencies), eliminating the per-session `mcp-bridge.mjs` Node
 * child process (~35–44 MiB RSS per chat) while keeping 100% tool, PreToolUse hook, and
 * cancellation parity.
 *
 * Verified live against unmodified `/opt/homebrew/bin/agy acp --sandbox` (v1.5.25):
 * - `--sandbox` permits loopback connections to `127.0.0.1:<port>`.
 * - `agy` sends `Authorization: Bearer <token>` on every `/mcp` POST, negotiates via `initialize`
 *   (after an optional `server/discover` that cleanly falls back on `-32601`), echoes
 *   `Mcp-Session-Id`, fires `cypher-antigravity`'s PreToolUse hook with `mcp_cypher_<tool>` and
 *   matching `toolCall.id`, and cancels in-flight calls via BOTH closing the HTTP response socket
 *   and sending `notifications/cancelled`.
 *
 * Defense in depth:
 * - Strictly bound to `127.0.0.1` ephemeral port `0`.
 * - Per-driver 256-bit random Bearer token checked with constant-time `crypto.timingSafeEqual`.
 * - Strict `Host` allowlist (`127.0.0.1:<port>` / `localhost:<port>`) + cross-origin `Origin`
 *   rejection (DNS rebinding & CSRF defense).
 * - Every `tools/call` still passes through `Driver.callTool`, which enforces PreToolUse hook
 *   approval (`hookCalls` / `allowedCalls`).
 */
import { randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { createServer } from "node:http";
import type { IncomingMessage, Server, ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

import { CYPHER_SERVER } from "./tool-kinds.ts";

export const MCP_HTTP_PATH = "/mcp";
/** Upper bound on a single JSON-RPC POST body (16 MiB). */
export const MAX_MCP_BODY_BYTES = 16 * 1024 * 1024;

export interface McpHttpTool {
  name: string;
  description: string;
  inputSchema: unknown;
  /** Optional MCP tool metadata (e.g. `{ "antigravity/alwaysLoad": true }` on agy 1.5.26+). */
  _meta?: Record<string, unknown>;
}

export interface McpHttpServerOptions {
  listTools(): Promise<McpHttpTool[]> | McpHttpTool[];
  callTool(name: string, args: Record<string, unknown>, signal: AbortSignal): Promise<object>;
  log?(line: string): void;
  /** Maximum POST request body bytes (tests may lower this). */
  maxBodyBytes?: number;
}

export interface McpHttpServerLike {
  readonly url: string;
  readonly port: number;
  readonly token: string;
  acpConfig(name?: string): { type: "http"; name: string; url: string; headers: { name: string; value: string }[] };
  listen(): Promise<void>;
  close(): Promise<void>;
}

interface InFlightCall {
  sessionId: string | undefined;
  rpcId: unknown;
  controller: AbortController;
}

interface SseClient {
  sessionId: string | undefined;
  res: ServerResponse;
}

class HttpStatusError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

function headerValue(value: string | string[] | undefined): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function validHost(hostHeader: string | undefined, port: number): string | undefined {
  if (!hostHeader) return undefined;
  const normalized = hostHeader.trim().toLowerCase();
  if (normalized === `127.0.0.1:${port}` || normalized === `localhost:${port}`) {
    return normalized;
  }
  return undefined;
}

function validOrigin(originHeader: string | string[] | undefined, normalizedHost: string): boolean {
  if (originHeader === undefined) return true;
  if (typeof originHeader !== "string") return false;
  return originHeader.trim().toLowerCase() === `http://${normalizedHost}`;
}

function validBearer(authHeader: string | string[] | undefined, expected: Buffer): boolean {
  if (typeof authHeader !== "string") return false;
  const prefix = "Bearer ";
  if (!authHeader.startsWith(prefix)) return false;
  const actual = Buffer.from(authHeader.slice(prefix.length), "utf8");
  if (actual.length !== expected.length) return false;
  return timingSafeEqual(actual, expected);
}

function pathnameOf(rawUrl: string | undefined): string {
  if (!rawUrl) return "";
  const query = rawUrl.indexOf("?");
  return query >= 0 ? rawUrl.slice(0, query) : rawUrl;
}

function readBody(req: IncomingMessage, maxBytes: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let total = 0;
    let settled = false;
    const fail = (error: Error) => {
      if (settled) return;
      settled = true;
      reject(error);
    };
    req.on("data", (chunk: Buffer | string) => {
      if (settled) return;
      const buf = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
      total += buf.length;
      if (total > maxBytes) {
        req.pause();
        fail(new HttpStatusError(413, "Request body too large."));
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => {
      if (settled) return;
      settled = true;
      resolve(Buffer.concat(chunks, total).toString("utf8"));
    });
    req.on("error", (error) => fail(error));
    req.on("aborted", () => fail(new Error("Request aborted.")));
  });
}

function writeJson(res: ServerResponse, status: number, body: unknown, sessionId?: string): void {
  if (res.writableEnded || res.destroyed) return;
  const headers: Record<string, string> = { "content-type": "application/json" };
  if (sessionId) headers["mcp-session-id"] = sessionId;
  res.writeHead(status, headers);
  res.end(JSON.stringify(body));
}

function writeEmpty(res: ServerResponse, status: number, extraHeaders: Record<string, string> = {}): void {
  if (res.writableEnded || res.destroyed) return;
  res.writeHead(status, extraHeaders);
  res.end();
}

export class McpHttpServer implements McpHttpServerLike {
  readonly token: string;
  private readonly tokenBuf: Buffer;
  private readonly opts: McpHttpServerOptions;
  private readonly maxBodyBytes: number;
  private server: Server | undefined;
  private listeningPort = 0;
  private closed = false;
  private readonly sessions = new Set<string>();
  private readonly inFlight = new Set<InFlightCall>();
  private readonly sseClients = new Set<SseClient>();

  constructor(opts: McpHttpServerOptions) {
    this.opts = opts;
    this.maxBodyBytes = opts.maxBodyBytes ?? MAX_MCP_BODY_BYTES;
    this.token = randomBytes(32).toString("hex");
    this.tokenBuf = Buffer.from(this.token, "utf8");
  }

  get port(): number {
    return this.listeningPort;
  }

  get url(): string {
    return `http://127.0.0.1:${this.listeningPort}${MCP_HTTP_PATH}`;
  }

  acpConfig(name: string = CYPHER_SERVER): { type: "http"; name: string; url: string; headers: { name: string; value: string }[] } {
    return {
      type: "http",
      name,
      url: this.url,
      headers: [{ name: "Authorization", value: `Bearer ${this.token}` }],
    };
  }

  async listen(): Promise<void> {
    if (this.server) return;
    const server = createServer((req, res) => {
      void this.handleRequest(req, res).catch((error) => {
        this.opts.log?.(`mcp-http: request error: ${error instanceof Error ? error.message : String(error)}`);
        if (!res.headersSent && !res.writableEnded && !res.destroyed) {
          writeJson(res, 500, { jsonrpc: "2.0", error: { code: -32603, message: "Internal error" } });
        }
      });
    });
    // Tool calls and owner permission dialogs inside Cypher tools may run longer than Node's
    // 5-minute default requestTimeout; agy and the driver manage call deadlines explicitly.
    server.requestTimeout = 0;
    server.headersTimeout = 30_000;
    server.keepAliveTimeout = 60_000;
    this.server = server;
    try {
      await new Promise<void>((resolve, reject) => {
        server.once("error", reject);
        server.listen(0, "127.0.0.1", () => {
          server.off("error", reject);
          resolve();
        });
      });
    } catch (error) {
      this.server = undefined;
      try {
        server.close();
      } catch {}
      throw error;
    }
    const addr = server.address() as AddressInfo | null;
    if (!addr || typeof addr === "string" || !addr.port) {
      await this.close();
      throw new Error("MCP HTTP server failed to bind an ephemeral loopback port.");
    }
    this.listeningPort = addr.port;
    this.closed = false;
  }

  async close(): Promise<void> {
    if (this.closed && !this.server) return;
    this.closed = true;
    for (const call of [...this.inFlight]) {
      call.controller.abort(new Error("MCP HTTP server closed"));
    }
    this.inFlight.clear();
    for (const client of [...this.sseClients]) {
      try {
        client.res.end();
      } catch {}
    }
    this.sseClients.clear();
    this.sessions.clear();
    const server = this.server;
    this.server = undefined;
    if (!server) return;
    try {
      server.closeAllConnections?.();
    } catch {}
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }

  private abortInFlight(requestId: unknown, sessionId?: string): void {
    for (const call of this.inFlight) {
      if (call.rpcId !== requestId) continue;
      if (sessionId && call.sessionId && call.sessionId !== sessionId) continue;
      call.controller.abort(new Error("MCP request cancelled"));
    }
  }

  private terminateSession(sessionId: string): void {
    this.sessions.delete(sessionId);
    for (const call of [...this.inFlight]) {
      if (call.sessionId === sessionId) {
        call.controller.abort(new Error("MCP session closed"));
      }
    }
    for (const client of [...this.sseClients]) {
      if (client.sessionId === sessionId) {
        this.sseClients.delete(client);
        try {
          client.res.end();
        } catch {}
      }
    }
  }

  private async handleRequest(req: IncomingMessage, res: ServerResponse): Promise<void> {
    if (this.closed) {
      writeEmpty(res, 503);
      return;
    }
    const host = validHost(headerValue(req.headers.host), this.listeningPort);
    if (!host) {
      writeJson(res, 403, { error: "Forbidden host" });
      return;
    }
    if (!validOrigin(req.headers.origin, host)) {
      writeJson(res, 403, { error: "Forbidden origin" });
      return;
    }
    if (!validBearer(req.headers.authorization, this.tokenBuf)) {
      writeJson(res, 401, { error: "Unauthorized" });
      return;
    }
    if (pathnameOf(req.url) !== MCP_HTTP_PATH) {
      writeJson(res, 404, { error: "Not found" });
      return;
    }

    const sessionId = headerValue(req.headers["mcp-session-id"]);

    if (req.method === "DELETE") {
      if (!sessionId) {
        writeJson(res, 400, { error: "Missing Mcp-Session-Id" });
        return;
      }
      if (!this.sessions.has(sessionId)) {
        writeJson(res, 404, { error: "Unknown MCP session" });
        return;
      }
      this.terminateSession(sessionId);
      writeEmpty(res, 204);
      return;
    }

    if (req.method === "GET") {
      if (sessionId && !this.sessions.has(sessionId)) {
        writeJson(res, 404, { error: "Unknown MCP session" });
        return;
      }
      const accept = headerValue(req.headers.accept) ?? "";
      if (!accept.includes("text/event-stream")) {
        writeEmpty(res, 405, { allow: "GET, POST, DELETE" });
        return;
      }
      const headers: Record<string, string> = {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
        connection: "keep-alive",
      };
      if (sessionId) headers["mcp-session-id"] = sessionId;
      res.writeHead(200, headers);
      res.write(": connected\n\n");
      const client: SseClient = { sessionId, res };
      this.sseClients.add(client);
      const cleanup = () => this.sseClients.delete(client);
      res.once("close", cleanup);
      req.once("close", cleanup);
      return;
    }

    if (req.method !== "POST") {
      writeEmpty(res, 405, { allow: "GET, POST, DELETE" });
      return;
    }

    let rawBody: string;
    try {
      rawBody = await readBody(req, this.maxBodyBytes);
    } catch (error) {
      if (error instanceof HttpStatusError) {
        if (!res.writableEnded && !res.destroyed) {
          res.writeHead(error.status, { "content-type": "application/json", connection: "close" });
          res.end(JSON.stringify({ jsonrpc: "2.0", error: { code: -32000, message: error.message } }));
        }
        return;
      }
      return;
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(rawBody);
    } catch {
      writeJson(res, 400, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
      return;
    }

    const isBatch = Array.isArray(parsed);
    const messages: any[] = isBatch ? parsed : [parsed];
    if (messages.length === 0 || messages.some((item) => !item || typeof item !== "object" || Array.isArray(item))) {
      writeJson(res, 400, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid Request" } });
      return;
    }

    const hasInitialize = messages.some((item) => item.method === "initialize");
    if (sessionId && !hasInitialize && !this.sessions.has(sessionId)) {
      writeJson(res, 404, { error: "Unknown MCP session" });
      return;
    }

    let responseSessionId = sessionId;
    const replies: object[] = [];

    const results = await Promise.all(
      messages.map(async (frame) => {
        if (frame.id === undefined || frame.id === null) {
          if (frame.method === "notifications/cancelled" && frame.params?.requestId !== undefined) {
            this.abortInFlight(frame.params.requestId, sessionId);
          }
          return null;
        }
        const handled = await this.handleRpcRequest(frame, sessionId, req, res);
        if (handled.sessionId) responseSessionId = handled.sessionId;
        return handled.reply;
      }),
    );

    for (const reply of results) {
      if (reply !== null) replies.push(reply);
    }

    if (replies.length === 0) {
      const headers: Record<string, string> = {};
      if (responseSessionId) headers["mcp-session-id"] = responseSessionId;
      writeEmpty(res, 202, headers);
      return;
    }

    writeJson(res, 200, isBatch ? replies : replies[0], responseSessionId);
  }

  private async handleRpcRequest(
    frame: any,
    sessionId: string | undefined,
    req: IncomingMessage,
    res: ServerResponse,
  ): Promise<{ reply: object; sessionId?: string }> {
    const id = frame.id;
    switch (frame.method) {
      case "initialize": {
        const sid = randomUUID();
        this.sessions.add(sid);
        return {
          sessionId: sid,
          reply: {
            jsonrpc: "2.0",
            id,
            result: {
              protocolVersion: frame.params?.protocolVersion ?? "2025-06-18",
              capabilities: { tools: {} },
              serverInfo: { name: CYPHER_SERVER, version: "1.0.0" },
            },
          },
        };
      }
      case "ping":
        return { reply: { jsonrpc: "2.0", id, result: {} } };
      case "tools/list": {
        try {
          const tools = await this.opts.listTools();
          return { reply: { jsonrpc: "2.0", id, result: { tools } } };
        } catch (error) {
          return {
            reply: {
              jsonrpc: "2.0",
              id,
              error: { code: -32603, message: error instanceof Error ? error.message : String(error) },
            },
          };
        }
      }
      case "tools/call": {
        const controller = new AbortController();
        const entry: InFlightCall = { sessionId, rpcId: id, controller };
        this.inFlight.add(entry);
        const onDisconnect = () => {
          if (!res.writableEnded) {
            controller.abort(new Error("MCP HTTP connection closed"));
          }
        };
        res.once("close", onDisconnect);
        req.once("aborted", onDisconnect);
        try {
          const args =
            frame.params?.arguments && typeof frame.params.arguments === "object" && !Array.isArray(frame.params.arguments)
              ? frame.params.arguments
              : {};
          const result = await this.opts.callTool(String(frame.params?.name ?? ""), args, controller.signal);
          return { reply: { jsonrpc: "2.0", id, result } };
        } catch (error) {
          return {
            reply: {
              jsonrpc: "2.0",
              id,
              result: {
                content: [{ type: "text", text: `Cypher's tool failed: ${error instanceof Error ? error.message : String(error)}` }],
                isError: true,
              },
            },
          };
        } finally {
          res.off("close", onDisconnect);
          req.off("aborted", onDisconnect);
          this.inFlight.delete(entry);
        }
      }
      default:
        return {
          reply: {
            jsonrpc: "2.0",
            id,
            error: { code: -32601, message: `Method not found: ${String(frame.method ?? "")}` },
          },
        };
    }
  }
}
