/**
 * A JSON-RPC 2.0 peer over newline-delimited stdio: the driver's side of ACP with the owner's
 * unmodified `agy acp` (docs/design/antigravity.md §2). Requests both ways (the driver's
 * `session/*`, agy's `session/request_permission` and `elicitation/create`), notifications
 * (`session/update`), nothing ACP-specific beyond the frame shape.
 */
import type { Readable, Writable } from "node:stream";

export class RpcError extends Error {
  code: number;
  data: unknown;
  constructor(code: number, message: string, data?: unknown) {
    super(message);
    this.code = code;
    this.data = data;
  }
}

/** ACP's auth-required error (antigravity.md §Q7: the code agy is expected to use; not verified live, R8). */
export const AUTH_REQUIRED = -32000;

export function isAuthError(error: unknown): boolean {
  if (!(error instanceof RpcError)) return false;
  return error.code === AUTH_REQUIRED || /auth/i.test(error.message);
}

/**
 * A request's answer handled in stream order: called synchronously as the response line is read,
 * before the next line (a notification right behind it) is dispatched. A promise's `.then` runs only
 * after every line of the chunk that carried the response, so a reply and the updates agy wrote
 * after it would be seen in the wrong order whenever agy's writes reach us in one read.
 */
export type InOrder = { result(value: any): void; error(error: Error): void };

/** An in-order handler that throws must not stop the lines behind it (as a notification handler's error). */
function settleInOrder(call: () => void): void {
  try {
    call();
  } catch (error) {
    process.stderr.write(`agy-driver: ${String((error as Error)?.stack ?? error)}\n`);
  }
}

type Pending = { resolve: (value: any) => void; reject: (error: Error) => void; method: string; inOrder?: InOrder };

export interface AcpHandlers {
  /** A request from agy: its result, or throw an RpcError. */
  request(method: string, params: any, id: unknown): Promise<unknown>;
  notification(method: string, params: any): void;
  /** Each frame as it arrives (tests, logs). */
  frame?(frame: any, direction: "in" | "out"): void;
}

export class AcpClient {
  private nextId = 1;
  private pending = new Map<unknown, Pending>();
  private buffer = "";
  private closed = false;
  private readonly output: Writable;
  private readonly handlers: AcpHandlers;
  /** Settles when the stream ends (agy exited or closed stdout). */
  readonly ended: Promise<void>;

  constructor(input: Readable, output: Writable, handlers: AcpHandlers) {
    this.output = output;
    this.handlers = handlers;
    input.setEncoding("utf8");
    input.on("data", (chunk: string) => {
      this.buffer += chunk;
      let at: number;
      while ((at = this.buffer.indexOf("\n")) >= 0) {
        const line = this.buffer.slice(0, at);
        this.buffer = this.buffer.slice(at + 1);
        this.dispatch(line);
      }
    });
    this.ended = new Promise((resolve) => {
      const end = () => {
        if (this.closed) return resolve();
        this.closed = true;
        for (const [, pending] of this.pending) {
          const error = new RpcError(-32099, `Antigravity exited before answering ${pending.method}.`);
          settleInOrder(() => pending.inOrder?.error(error));
          pending.reject(error);
        }
        this.pending.clear();
        resolve();
      };
      input.on("end", end);
      input.on("close", end);
      input.on("error", end);
    });
    output.on("error", () => {});
  }

  get isClosed(): boolean {
    return this.closed;
  }

  private write(frame: object): void {
    if (this.closed) return;
    this.handlers.frame?.(frame, "out");
    try {
      this.output.write(`${JSON.stringify(frame)}\n`);
    } catch {
      // agy's stdin is gone: `ended` reports it.
    }
  }

  /**
   * A request; `onId` learns the JSON-RPC id before it leaves (the mapper keys prompts by it);
   * `inOrder` gets the answer in stream order (see `InOrder`), before the promise settles.
   */
  request<T = any>(method: string, params: unknown, onId?: (id: number) => void, inOrder?: InOrder): Promise<T> {
    if (this.closed) {
      const error = new RpcError(-32099, `Antigravity is not running (${method}).`);
      inOrder?.error(error);
      return Promise.reject(error);
    }
    const id = this.nextId++;
    onId?.(id);
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve, reject, method, ...(inOrder ? { inOrder } : {}) });
      this.write({ jsonrpc: "2.0", id, method, params });
    });
  }

  notify(method: string, params: unknown): void {
    this.write({ jsonrpc: "2.0", method, params });
  }

  private dispatch(line: string): void {
    const text = line.endsWith("\r") ? line.slice(0, -1) : line;
    if (!text.trim()) return;
    let frame: any;
    try {
      frame = JSON.parse(text);
    } catch {
      process.stderr.write(`agy-driver: agy wrote a line that is not JSON: ${text.slice(0, 200)}\n`);
      return;
    }
    this.handlers.frame?.(frame, "in");
    if (frame.method && frame.id !== undefined && frame.id !== null) {
      const id = frame.id;
      this.handlers.request(frame.method, frame.params, id).then(
        (result) => this.write({ jsonrpc: "2.0", id, result: result ?? null }),
        (error) => this.write({ jsonrpc: "2.0", id, error: { code: error instanceof RpcError ? error.code : -32603, message: error instanceof Error ? error.message : String(error) } }),
      );
      return;
    }
    if (frame.method) {
      try {
        this.handlers.notification(frame.method, frame.params);
      } catch (error) {
        process.stderr.write(`agy-driver: ${String((error as Error)?.stack ?? error)}\n`);
      }
      return;
    }
    const pending = this.pending.get(frame.id);
    if (!pending) return;
    this.pending.delete(frame.id);
    if (frame.error) {
      const error = new RpcError(frame.error.code ?? -32603, String(frame.error.message ?? "error"), frame.error.data);
      settleInOrder(() => pending.inOrder?.error(error));
      pending.reject(error);
    } else {
      settleInOrder(() => pending.inOrder?.result(frame.result));
      pending.resolve(frame.result);
    }
  }
}
