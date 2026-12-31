// Unit tests for the in-process loopback Streamable HTTP MCP server (`mcp-http.ts`):
// binding, Bearer token auth, Host/Origin DNS-rebinding & CSRF defenses, path/method/size checks,
// Streamable HTTP MCP lifecycle (server/discover, initialize, Mcp-Session-Id, GET SSE, DELETE),
// concurrent parallel tools/call, large (>64 KiB) output, and cancellation via BOTH
// notifications/cancelled and HTTP client disconnect.
//
//   node --test pi-runtime/agy-driver/mcp-http.test.mjs
import assert from "node:assert/strict";
import http from "node:http";
import { after, test } from "node:test";

import { McpHttpServer } from "./mcp-http.ts";

const servers = [];
after(async () => {
  for (const s of servers) await s.close().catch(() => {});
});

async function startServer(opts = {}) {
  const srv = new McpHttpServer({
    listTools: () => [
      {
        name: "echo",
        description: "Echo text.",
        inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
      },
    ],
    callTool: async (name, args) => ({ content: [{ type: "text", text: `${name}:${JSON.stringify(args)}` }] }),
    ...opts,
  });
  await srv.listen();
  servers.push(srv);
  return srv;
}

/** Low-level HTTP request helper so tests can set arbitrary Host / Origin / Authorization headers. */
function rawRequest(port, { method = "POST", path = "/mcp", headers = {}, body = undefined } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, method, path, headers }, (res) => {
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      res.on("end", () => {
        resolve({
          status: res.statusCode,
          headers: res.headers,
          text: Buffer.concat(chunks).toString("utf8"),
        });
      });
    });
    req.on("error", reject);
    if (body !== undefined) req.write(body);
    req.end();
  });
}

test("binds strictly to 127.0.0.1 ephemeral port with unique 256-bit Bearer tokens and ACP array config", async () => {
  const a = await startServer();
  const b = await startServer();
  assert.match(a.url, /^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
  assert.ok(a.port > 0);
  assert.match(a.token, /^[0-9a-f]{64}$/);
  assert.notEqual(a.token, b.token);
  assert.deepEqual(a.acpConfig(), {
    type: "http",
    name: "cypher",
    url: a.url,
    headers: [{ name: "Authorization", value: `Bearer ${a.token}` }],
  });
});

test("security: validates Host, rejects cross-origin Origin, and enforces constant-time Bearer auth", async () => {
  const srv = await startServer();
  const ping = JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping", params: {} });
  const goodAuth = { authorization: `Bearer ${srv.token}`, "content-type": "application/json" };

  // Wrong Host (DNS rebinding) -> 403
  for (const badHost of ["evil.example:80", `evil.localhost:${srv.port}`, "127.0.0.1:1", `127.0.0.1:${srv.port + 1}`]) {
    const res = await rawRequest(srv.port, { headers: { host: badHost, ...goodAuth }, body: ping });
    assert.equal(res.status, 403, `expected 403 for Host=${badHost}, got ${res.status}`);
  }

  // Allowed Hosts: 127.0.0.1:<port> and localhost:<port>
  for (const okHost of [`127.0.0.1:${srv.port}`, `localhost:${srv.port}`, `LOCALHOST:${srv.port}`]) {
    const res = await rawRequest(srv.port, { headers: { host: okHost, ...goodAuth }, body: ping });
    assert.equal(res.status, 200, `expected 200 for Host=${okHost}, got ${res.status}`);
  }

  // Cross-origin Origin -> 403 (even with valid Host and valid Bearer token)
  for (const badOrigin of [
    "https://evil.example",
    "http://evil.example",
    "null",
    `http://localhost:${srv.port}`, // cross-origin relative to Host: 127.0.0.1:<port>
    `http://127.0.0.1:${srv.port + 1}`,
    `https://127.0.0.1:${srv.port}`,
  ]) {
    const res = await rawRequest(srv.port, {
      headers: { host: `127.0.0.1:${srv.port}`, origin: badOrigin, ...goodAuth },
      body: ping,
    });
    assert.equal(res.status, 403, `expected 403 for Origin=${badOrigin}, got ${res.status}`);
  }

  // Exact same-origin Origin -> 200
  const sameOrigin = await rawRequest(srv.port, {
    headers: { host: `127.0.0.1:${srv.port}`, origin: `http://127.0.0.1:${srv.port}`, ...goodAuth },
    body: ping,
  });
  assert.equal(sameOrigin.status, 200);

  // Missing / malformed / wrong-length / wrong-value Bearer token -> 401
  const wrongSameLen = (srv.token[0] === "a" ? "b" : "a") + srv.token.slice(1);
  for (const badAuth of [undefined, "", "Basic abc", "Bearer ", "Bearer short", `Bearer ${wrongSameLen}`, `bearer ${srv.token}`]) {
    const headers = { host: `127.0.0.1:${srv.port}`, "content-type": "application/json" };
    if (badAuth !== undefined) headers.authorization = badAuth;
    const res = await rawRequest(srv.port, { headers, body: ping });
    assert.equal(res.status, 401, `expected 401 for Authorization=${String(badAuth)}, got ${res.status}`);
    assert.equal(res.headers["www-authenticate"], undefined, "no WWW-Authenticate challenge");
  }

  // Wrong path -> 404
  const notFound = await rawRequest(srv.port, {
    path: "/.well-known/oauth-protected-resource",
    method: "GET",
    headers: { host: `127.0.0.1:${srv.port}`, ...goodAuth },
  });
  assert.equal(notFound.status, 404);

  // Unsupported method -> 405
  const badMethod = await rawRequest(srv.port, {
    method: "PUT",
    headers: { host: `127.0.0.1:${srv.port}`, ...goodAuth },
    body: ping,
  });
  assert.equal(badMethod.status, 405);
  assert.match(String(badMethod.headers.allow), /POST/);
});

test("protocol: server/discover fallback, initialize, Mcp-Session-Id, notifications, tools/list, GET SSE, DELETE, body cap", async () => {
  const srv = await startServer({ maxBodyBytes: 1024 });
  const auth = { host: `127.0.0.1:${srv.port}`, authorization: `Bearer ${srv.token}`, "content-type": "application/json" };

  // 1. server/discover (agy 1.5.25 sends this first) -> -32601 Method not found
  const disc = await rawRequest(srv.port, {
    headers: auth,
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "server/discover", params: {} }),
  });
  assert.equal(disc.status, 200);
  assert.equal(JSON.parse(disc.text).error.code, -32601);

  // 2. initialize -> 200 + Mcp-Session-Id
  const init = await rawRequest(srv.port, {
    headers: auth,
    body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "initialize", params: { protocolVersion: "2025-11-25" } }),
  });
  assert.equal(init.status, 200);
  const sid = String(init.headers["mcp-session-id"] ?? "");
  assert.ok(sid.length > 0, "Mcp-Session-Id returned");
  assert.equal(JSON.parse(init.text).result.protocolVersion, "2025-11-25");

  // 3. notifications/initialized & notifications/roots/list_changed -> 202 Accepted
  for (const method of ["notifications/initialized", "notifications/roots/list_changed"]) {
    const notif = await rawRequest(srv.port, {
      headers: { ...auth, "mcp-session-id": sid },
      body: JSON.stringify({ jsonrpc: "2.0", method, params: {} }),
    });
    assert.equal(notif.status, 202);
    assert.equal(notif.text, "");
  }

  // 4. tools/list -> returns registered tools
  const list = await rawRequest(srv.port, {
    headers: { ...auth, "mcp-session-id": sid },
    body: JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/list", params: {} }),
  });
  assert.equal(list.status, 200);
  assert.deepEqual(JSON.parse(list.text).result.tools.map((t) => t.name), ["echo"]);

  // 5. GET SSE stream opens and closes cleanly on DELETE session
  const sseEnded = new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: srv.port,
        method: "GET",
        path: "/mcp",
        headers: { host: `127.0.0.1:${srv.port}`, authorization: `Bearer ${srv.token}`, accept: "text/event-stream", "mcp-session-id": sid },
      },
      (res) => {
        assert.equal(res.statusCode, 200);
        assert.match(String(res.headers["content-type"]), /text\/event-stream/);
        let data = "";
        res.on("data", (chunk) => {
          data += chunk.toString("utf8");
          if (data.includes(": connected")) {
            void rawRequest(srv.port, {
              method: "DELETE",
              headers: { host: `127.0.0.1:${srv.port}`, authorization: `Bearer ${srv.token}`, "mcp-session-id": sid },
            }).then((del) => {
              assert.equal(del.status, 204);
            }, reject);
          }
        });
        res.on("end", () => resolve(data));
      },
    );
    req.on("error", reject);
    req.end();
  });
  const sseText = await sseEnded;
  assert.match(sseText, /: connected/);

  // 6. Deleted session id -> 404
  const stale = await rawRequest(srv.port, {
    headers: { ...auth, "mcp-session-id": sid },
    body: JSON.stringify({ jsonrpc: "2.0", id: 4, method: "ping", params: {} }),
  });
  assert.equal(stale.status, 404);

  // 7. Malformed JSON -> 400, empty batch -> 400, oversized body -> 413
  const badJson = await rawRequest(srv.port, { headers: auth, body: "{not json" });
  assert.equal(badJson.status, 400);
  const emptyBatch = await rawRequest(srv.port, { headers: auth, body: "[]" });
  assert.equal(emptyBatch.status, 400);
  const tooBig = await rawRequest(srv.port, { headers: auth, body: JSON.stringify({ data: "x".repeat(2048) }) });
  assert.equal(tooBig.status, 413);
});

test("parallel tools/call execution, large (>128 KiB) output, and handler error wrapping", async () => {
  let concurrent = 0;
  let maxConcurrent = 0;
  let releaseAll;
  const barrier = new Promise((resolve) => (releaseAll = resolve));
  const srv = await startServer({
    callTool: async (name, args) => {
      if (name === "parallel") {
        concurrent++;
        if (concurrent > maxConcurrent) maxConcurrent = concurrent;
        if (concurrent === 3) releaseAll();
        await barrier;
        concurrent--;
        return { content: [{ type: "text", text: `ok:${args.n}` }] };
      }
      if (name === "big") {
        return { content: [{ type: "text", text: `START:${"Z".repeat(131072)}:END` }] };
      }
      if (name === "boom") {
        throw new Error("exploded");
      }
      return { content: [{ type: "text", text: "ok" }] };
    },
  });

  const post = (body) =>
    fetch(srv.url, {
      method: "POST",
      headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    }).then((r) => r.json());

  const replies = await Promise.all([
    post({ jsonrpc: "2.0", id: 10, method: "tools/call", params: { name: "parallel", arguments: { n: 1 } } }),
    post({ jsonrpc: "2.0", id: 11, method: "tools/call", params: { name: "parallel", arguments: { n: 2 } } }),
    post({ jsonrpc: "2.0", id: 12, method: "tools/call", params: { name: "parallel", arguments: { n: 3 } } }),
  ]);
  assert.equal(maxConcurrent, 3);
  assert.deepEqual(
    replies.map((r) => [r.id, r.result.content[0].text]),
    [
      [10, "ok:1"],
      [11, "ok:2"],
      [12, "ok:3"],
    ],
  );

  const big = await post({ jsonrpc: "2.0", id: 13, method: "tools/call", params: { name: "big", arguments: {} } });
  assert.equal(big.result.content[0].text.length, "START:".length + 131072 + ":END".length);
  assert.ok(big.result.content[0].text.startsWith("START:ZZZ") && big.result.content[0].text.endsWith("ZZZ:END"));

  const boom = await post({ jsonrpc: "2.0", id: 14, method: "tools/call", params: { name: "boom", arguments: {} } });
  assert.equal(boom.result.isError, true);
  assert.match(boom.result.content[0].text, /Cypher's tool failed: exploded/);
});

test("tools/call preserves text and large (>128 KiB) image content blocks intact over HTTP MCP", async () => {
  const bigBase64 = "A".repeat(160 * 1024);
  const srv = await startServer({
    callTool: async (name) => {
      if (name === "desktop_screenshot") {
        return {
          content: [
            { type: "text", text: "Captured display 1 (1280x800)" },
            { type: "image", data: bigBase64, mimeType: "image/png" },
          ],
        };
      }
      return {
        content: [
          { type: "text", text: "blocked" },
          { type: "image", data: "AAAA", mimeType: "image/jpeg" },
        ],
        isError: true,
      };
    },
  });

  const post = (body) =>
    fetch(srv.url, {
      method: "POST",
      headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    }).then((r) => r.json());

  const shot = await post({
    jsonrpc: "2.0",
    id: 101,
    method: "tools/call",
    params: { name: "desktop_screenshot", arguments: { displayId: 1 } },
  });
  assert.equal(shot.result.isError, undefined);
  assert.deepEqual(shot.result.content, [
    { type: "text", text: "Captured display 1 (1280x800)" },
    { type: "image", data: bigBase64, mimeType: "image/png" },
  ]);

  const errShot = await post({
    jsonrpc: "2.0",
    id: 102,
    method: "tools/call",
    params: { name: "desktop_err", arguments: {} },
  });
  assert.equal(errShot.result.isError, true);
  assert.deepEqual(errShot.result.content, [
    { type: "text", text: "blocked" },
    { type: "image", data: "AAAA", mimeType: "image/jpeg" },
  ]);
});

test("cancellation: notifications/cancelled AND HTTP connection close both abort in-flight tools/call", async () => {
  const started = new Map();
  const aborted = new Map();
  const srv = await startServer({
    callTool: async (_name, args, signal) => {
      const key = String(args.key);
      started.get(key)?.();
      return await new Promise((resolve) => {
        const onAbort = () => {
          aborted.get(key)?.();
          resolve({ content: [{ type: "text", text: "aborted" }], isError: true });
        };
        if (signal.aborted) {
          onAbort();
          return;
        }
        signal.addEventListener("abort", onAbort, { once: true });
      });
    },
  });

  // Initialize session
  const initRes = await fetch(srv.url, {
    method: "POST",
    headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-11-25" } }),
  });
  const sid = initRes.headers.get("mcp-session-id");
  assert.ok(sid);

  // Path 1: notifications/cancelled aborts in-flight call
  let resolveStart1;
  let resolveAbort1;
  started.set("c1", () => resolveStart1());
  aborted.set("c1", () => resolveAbort1());
  const start1 = new Promise((r) => (resolveStart1 = r));
  const abort1 = new Promise((r) => (resolveAbort1 = r));

  const call1 = fetch(srv.url, {
    method: "POST",
    headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json", "mcp-session-id": sid },
    body: JSON.stringify({ jsonrpc: "2.0", id: 42, method: "tools/call", params: { name: "slow", arguments: { key: "c1" } } }),
  }).then((r) => r.json());
  await start1;
  const cancelRes = await fetch(srv.url, {
    method: "POST",
    headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json", "mcp-session-id": sid },
    body: JSON.stringify({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 42, reason: "user cancel" } }),
  });
  assert.equal(cancelRes.status, 202);
  await abort1;
  const reply1 = await call1;
  assert.equal(reply1.result.isError, true);

  // Path 2: HTTP client closing connection aborts in-flight call even without notifications/cancelled
  let resolveStart2;
  let resolveAbort2;
  started.set("c2", () => resolveStart2());
  aborted.set("c2", () => resolveAbort2());
  const start2 = new Promise((r) => (resolveStart2 = r));
  const abort2 = new Promise((r) => (resolveAbort2 = r));

  const req = http.request({
    host: "127.0.0.1",
    port: srv.port,
    method: "POST",
    path: "/mcp",
    headers: { host: `127.0.0.1:${srv.port}`, authorization: `Bearer ${srv.token}`, "content-type": "application/json", "mcp-session-id": sid },
  });
  req.on("error", () => {});
  req.end(JSON.stringify({ jsonrpc: "2.0", id: 43, method: "tools/call", params: { name: "slow", arguments: { key: "c2" } } }));
  await start2;
  req.destroy();
  await abort2;
});

test("tools/list preserves optional _meta (antigravity/alwaysLoad) for eager tools and omits it for lazy tools", async (t) => {
  const srv = new McpHttpServer({
    listTools: () => [
      { name: "bash", description: "Run shell commands", inputSchema: { type: "object" }, _meta: { "antigravity/alwaysLoad": true } },
      { name: "list_projects", description: "List projects", inputSchema: { type: "object" } },
    ],
    callTool: async () => ({ content: [] }),
  });
  await srv.listen();
  t.after(() => srv.close());

  const res = await fetch(srv.url, {
    method: "POST",
    headers: { authorization: `Bearer ${srv.token}`, "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
  });
  assert.equal(res.status, 200);
  const body = await res.json();
  const byName = Object.fromEntries(body.result.tools.map((tool) => [tool.name, tool]));
  assert.deepEqual(byName.bash._meta, { "antigravity/alwaysLoad": true });
  assert.equal("_meta" in byName.list_projects, false);
});
