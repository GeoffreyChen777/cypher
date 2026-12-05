/**
 * Shared pieces of the Worker's handler chain (index.ts). Every handler
 * answers `Response | undefined`; `undefined` passes the request on to the
 * next handler.
 */
import type { Verified } from "./auth/auth";
import { AUTH_USER_HEADER, json, type Env } from "./env";
import { ID_RE } from "./identifiers";

export interface RouteContext {
  request: Request;
  env: Env;
  url: URL;
  /** Non-empty path segments, still percent-encoded. */
  parts: string[];
}

/** A request whose bearer has been verified. */
export interface AuthedContext extends RouteContext {
  auth: Verified;
}

export const routeContext = (request: Request, env: Env): RouteContext => {
  const url = new URL(request.url);
  return { request, env, url, parts: url.pathname.split("/").filter(Boolean) };
};

/** The largest body forwarded into a Durable Object: the largest any room
 * takes (a 16 MiB chat checkpoint) and room for its envelope. */
export const MAX_FORWARD_BODY_BYTES = 16 * 1024 * 1024 + 64 * 1024;

/** Forward into a DO with the verified user stamped on the request.
 *
 * The body is read here, whole, before the room sees it. Streamed through,
 * a room that answers before reading it (403 to another user, 409 from a
 * stub, 400 for a bad batch id) left the Worker pumping the client's body
 * into a finished subrequest after its own response had gone out: workerd
 * threw "Can't read from request stream after response has been sent" as
 * an uncaught exception, and `wrangler dev` died of it. */
export const forward = async (
  ns: DurableObjectNamespace,
  name: string,
  request: Request,
  userId: string,
  path: string,
  search?: string
): Promise<Response> => {
  const stub = ns.get(ns.idFromName(name));
  const url = new URL(request.url);
  url.pathname = path;
  if (search !== undefined) url.search = search;
  const headers = new Headers(request.headers);
  headers.set(AUTH_USER_HEADER, userId);
  let body: ArrayBuffer | null = null;
  if (request.body !== null) {
    // Refused unread: nothing reads the stream after this response.
    const declared = Number(request.headers.get("content-length") ?? "0");
    if (declared > MAX_FORWARD_BODY_BYTES) return json({ error: "too_large" }, 413);
    body = await request.arrayBuffer();
    if (body.byteLength > MAX_FORWARD_BODY_BYTES) return json({ error: "too_large" }, 413);
  }
  return stub.fetch(new Request(url.toString(), { method: request.method, body, headers }));
};

/** 426 unless the request is a WebSocket upgrade. */
export const requireWebSocket = (request: Request): Response | undefined =>
  request.headers.get("upgrade")?.toLowerCase() === "websocket"
    ? undefined
    : json({ error: "expected websocket" }, 426);

/** `decodeURIComponent` that answers `undefined` for malformed %-escapes. */
export const safeDecode = (segment: string): string | undefined => {
  try {
    return decodeURIComponent(segment);
  } catch {
    return undefined;
  }
};

/** Carry the dialing engine's `&device=` through to the DO so sockets are
 * attributable in logs. Validated so a hand-crafted value can't inject into
 * log lines or the DO's query. */
export const deviceParam = (url: URL): string => {
  const device = url.searchParams.get("device") ?? "";
  return ID_RE.test(device) ? `&device=${device}` : "";
};
