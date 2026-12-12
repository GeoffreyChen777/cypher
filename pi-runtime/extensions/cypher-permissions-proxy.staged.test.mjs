// The filtered network's proxy, from the staged Runtime: since Landstrip 0.18.39 it is
// @landstrip/landstrip-api's, which connects wherever a host resolves, so policy/sandbox.ts
// refuses non-public destinations after the domain gate, as @landstrip/landstrip/proxy (0.18.38)
// did itself. Loopback only: a local target server, no network, no Pi, no Landstrip binary.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { connect, createServer } from "node:net";
import { join } from "node:path";
import { test } from "node:test";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");

test("filter proxy: an approved host that is or resolves to a loopback address is refused; the domain gate is asked first", async () => {
  const target = createServer((socket) => socket.end("reached\n"));
  await new Promise((resolve) => target.listen(0, "127.0.0.1", resolve));
  const port = target.address().port;
  const before = process.env.PI_PACKAGE_DIR;
  // How the Runtime finds the proxy: from Pi's package dir (sandbox.ts requireLandstrip).
  process.env.PI_PACKAGE_DIR = join(stage, "pi");
  const asked = [];
  const { startFilterProxy } = await import(join(stage, "policy", "sandbox.ts"));
  const authorization = `Basic ${Buffer.from("cypher:t").toString("base64")}`;
  const proxy = await startFilterProxy({ isDomainAllowed: (domain) => (asked.push(domain), true), authorization });
  const tunnel = (host) =>
    new Promise((resolve) => {
      let reply = "";
      const socket = connect(proxy.port, "127.0.0.1", () =>
        socket.write(`CONNECT ${host}:${port} HTTP/1.1\r\nHost: ${host}:${port}\r\nProxy-Authorization: ${authorization}\r\n\r\n`),
      );
      socket.on("data", (chunk) => (reply += chunk));
      socket.on("close", () => resolve(reply));
      socket.on("error", () => resolve(reply));
      setTimeout(() => socket.destroy(), 3000);
    });
  try {
    for (const host of ["127.0.0.1", "localhost", "[::1]"]) {
      const reply = await tunnel(host);
      assert.match(reply, /^HTTP\/1\.1 403/, `${host}: ${JSON.stringify(reply)}`);
      assert.doesNotMatch(reply, /reached/, host);
    }
    assert.deepEqual(asked.slice(0, 2), ["127.0.0.1", "localhost"], "the domain gate is asked first, as before");
  } finally {
    await proxy.stop();
    target.close();
    if (before === undefined) delete process.env.PI_PACKAGE_DIR;
    else process.env.PI_PACKAGE_DIR = before;
  }
});
