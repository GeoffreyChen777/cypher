// Engine-owned adapter, injected as CYPHER_ENGINE_CLIENT_MODULE. It uses the
// locked ws dependency inside the isolated Pi Runtime, not system/global npm.
import { createRequire } from "node:module";
import { lstatSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";

function validateSocket(path) {
  if (typeof path !== "string" || !path.startsWith(`/tmp/cypher-ipc-${process.getuid()}/`)
      || Buffer.byteLength(path) > 100 || !/\/[a-f0-9]{32}\/agent\.sock$/.test(path)) {
    // Agents get the engine's keyless agent socket, never the keyed engine.sock.
    throw new Error("Invalid private Engine agent socket");
  }
  for (const [entry, socket] of [[dirname(dirname(path)), false], [dirname(path), false], [path, true]]) {
    const stat = lstatSync(entry);
    if (stat.uid !== process.getuid() || (stat.mode & 0o077) !== 0
        || (socket ? !stat.isSocket() : !stat.isDirectory())) {
      throw new Error("Engine socket is not private to this user");
    }
  }
}

const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");

function currentSessionCtx() {
  return globalThis[SESSION_CONTEXT_SYMBOL]?.getStore?.();
}

export async function connectEngine({ socketPath, timeoutMs = 5000 } = {}) {
  const ctx = currentSessionCtx();
  const resolvedSocket = socketPath ?? (ctx ? ctx.engineSocket : process.env.CYPHER_ENGINE_SOCKET);
  validateSocket(resolvedSocket);
  const packageDir = ctx?.packageDir ?? process.env.PI_PACKAGE_DIR;
  if (!packageDir) throw new Error("Isolated Pi Runtime package directory is missing");
  const require = createRequire(join(realpathSync(packageDir), "package.json"));
  const WebSocket = require("ws");
  const socket = new WebSocket(`ws+unix://${resolvedSocket}:/ipc`, "cypher.rpc.v1", {
    handshakeTimeout: timeoutMs, maxPayload: 16 * 1024 * 1024, perMessageDeflate: false,
  });
  await new Promise((resolve, reject) => {
    socket.once("open", resolve);
    socket.once("error", () => reject(new Error("Engine IPC handshake failed")));
  });
  let nextId = 1;
  const pending = new Map();
  const failAll = () => {
    for (const entry of pending.values()) entry.fail(new Error("Engine IPC disconnected"));
    pending.clear();
  };
  socket.on("close", failAll);
  socket.on("error", failAll);
  socket.on("message", (data) => {
    try {
      for (const line of data.toString().split("\n").filter(Boolean)) {
        const frame = JSON.parse(line);
        pending.get(frame.id)?.frame(frame);
      }
    } catch { socket.terminate(); failAll(); }
  });
  function send(frame) {
    if (socket.readyState !== WebSocket.OPEN) throw new Error("Engine IPC disconnected");
    socket.send(JSON.stringify(frame));
  }
  return {
    call(method, params = {}, { timeoutMs: requestTimeout = 10000, signal } = {}) {
      const id = nextId++;
      return new Promise((resolve, reject) => {
        if (signal?.aborted) {
          reject(new Error("Engine IPC request canceled"));
          return;
        }
        const onAbort = () => {
          try { send({ id, cancel: true }); } catch {}
          finish(new Error("Engine IPC request canceled"));
        };
        const finish = (error, value) => {
          clearTimeout(timer);
          signal?.removeEventListener("abort", onAbort);
          pending.delete(id);
          if (error) reject(error); else resolve(value);
        };
        const timer = setTimeout(() => {
          try { send({ id, cancel: true }); } catch {}
          finish(new Error("Engine IPC request timed out"));
        }, requestTimeout);
        signal?.addEventListener("abort", onAbort, { once: true });
        pending.set(id, { fail: finish, frame(frame) {
          if (frame.err !== undefined) finish(new Error(frame.err));
          else if ("ok" in frame) finish(null, frame.ok);
        } });
        try { send({ id, method, params }); } catch (error) { finish(error); }
      });
    },
    async *subscribe(method, params = {}, { signal } = {}) {
      const id = nextId++;
      const queue = [];
      let wake, ended = false, failure;
      const notify = () => { wake?.(); wake = undefined; };
      const fail = (error) => { failure = error; ended = true; notify(); };
      const abort = () => fail(new Error("Engine IPC subscription canceled"));
      pending.set(id, { fail, frame(frame) {
        if (frame.err !== undefined) return fail(new Error(frame.err));
        if ("item" in frame) {
          if (queue.length >= 256) return fail(new Error("Engine IPC subscription overflow"));
          queue.push(frame.item);
        }
        if (frame.done || "ok" in frame) ended = true;
        notify();
      } });
      signal?.addEventListener("abort", abort, { once: true });
      try {
        if (signal?.aborted) abort();
        if (!ended) send({ id, method, params });
        while (true) {
          if (failure) throw failure;
          if (queue.length) { yield queue.shift(); continue; }
          if (ended) return;
          await new Promise((resolve) => { wake = resolve; });
        }
      } finally {
        pending.delete(id);
        signal?.removeEventListener("abort", abort);
        try { send({ id, cancel: true }); } catch {}
      }
    },
    close() { socket.terminate(); failAll(); },
  };
}
