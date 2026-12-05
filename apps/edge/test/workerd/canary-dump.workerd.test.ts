/**
 * The canary check's dump and scan (docs/design/e2e-chats.md §14.3), on real
 * workerd: the dumpable rooms of test/canary/canary-do.ts, a real R2 bucket.
 *
 * Why it matters: the check is only as good as what it can see. A canary
 * stored plaintext must be found wherever the Edge keeps it — a row, a
 * chunked blob, a registry field, a base64 backup in R2 — and ciphertext
 * must not be reported. The dump must not exist in the production Edge.
 *
 * What must stay true: every DO that served a request is listed and dumped
 * (tables and KV); the scan finds a canary raw, in reassembled blobs and in
 * base64; envelopes in an `e2e1` room hold no canary; production rooms don't
 * answer the dump path.
 */
import { env } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { collectDump } from "../canary/canary-do";
import { CANARY_DUMP_PATH, CANARY_INDEX_PREFIX } from "../canary/canary-dump";
import { scanDump } from "../canary/canary-scan-core";
import { AUTH_USER_HEADER } from "../../src/env";
import { b64, envelope } from "./e2e-support";

const USER = "canary-user";
const CANARY = "CANARY-9d1e-plain";
const chat = (name: string) => env.CANARY_CHAT_ROOMS.get(env.CANARY_CHAT_ROOMS.idFromName(name));

describe("canary dump", () => {
  it("lists and dumps every room, and the scan finds plaintext wherever it is stored", async () => {
    const headers = { [AUTH_USER_HEADER]: USER };
    // A plaintext chat: a checkpoint bigger than one blob chunk (1.5 MB) with
    // the canary across the chunk boundary, and a row after it.
    const plain = chat("chat2/canary-plain");
    expect((await plain.fetch("https://chat/rows?device=d&batchId=b1", { method: "POST", headers, body: "first row" })).status).toBe(200);
    const big = new TextEncoder().encode(`${"x".repeat(1_500_000 - 5)}${CANARY}`);
    expect((await plain.fetch("https://chat/checkpoint?seqCovered=1", { method: "POST", headers: { ...headers, "x-chat2-frontier": "" }, body: big })).status).toBe(200);
    expect((await plain.fetch("https://chat/rows?device=d&batchId=b2", { method: "POST", headers, body: `row ${CANARY}` })).status).toBe(200);
    // An encrypted chat: envelopes only.
    const sealed = chat("e2e1/canary-sealed");
    expect((await sealed.fetch("https://chat/rows?device=d&batchId=b1&mode=e2e1", { method: "POST", headers, body: envelope("row") })).status).toBe(200);
    expect((await sealed.fetch("https://chat/checkpoint?seqCovered=1&mode=e2e1", {
      method: "POST", headers: { ...headers, "x-chat2-frontier": b64(envelope("frontier")) }, body: envelope("checkpoint")
    })).status).toBe(200);
    // A registry row with the canary in a plain field.
    const registry = env.CANARY_REGISTRY_ROOMS.get(env.CANARY_REGISTRY_ROOMS.idFromName("reg1/org/canary-user"));
    const pushed = await registry.fetch("https://registry/push?device=d", {
      method: "POST", headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify({ batch: "b", ops: [{ kind: "chats", id: "c1", op: "upsert", set: { id: "c1", title: `title ${CANARY}` }, hlc: "1764400000000-000000-d" }] })
    });
    expect(pushed.status).toBe(200);
    // A backup in R2, base64 inside JSON, as ChatRoom.alarm writes it.
    await env.BLOBS.put("backup/chat2/" + "a".repeat(64) + "/latest.json", JSON.stringify({ rows: [{ bytes: btoa(`backup ${CANARY}`) }] }));

    const dump = await collectDump({ ...env, CHAT_ROOMS: env.CANARY_CHAT_ROOMS, REGISTRY_ROOMS: env.CANARY_REGISTRY_ROOMS } as never);
    expect(dump.durableObjects.map((room) => room.className).sort()).toEqual(["ChatRoom", "ChatRoom", "RegistryRoom"]);
    expect(dump.r2.map((object) => object.key)).not.toContain(expect.stringMatching(CANARY_INDEX_PREFIX));
    const plainDump = dump.durableObjects.find((room) => room.id === env.CANARY_CHAT_ROOMS.idFromName("chat2/canary-plain").toString())!;
    expect(Object.keys(plainDump.tables).sort()).toEqual(["blobs", "meta", "rows"]);

    const hits = scanDump(dump, [CANARY, "never-stored"]);
    const where = hits.map((h) => `${h.how} ${h.where.replace(/[0-9a-f]{64}/g, "<id>")}`).sort();
    expect(where).toEqual([
      "base64 r2:backup/chat2/<id>/latest.json",
      "raw ChatRoom/<id>/blob:checkpoint",
      "raw ChatRoom/<id>/rows[0].bytes",
      "raw RegistryRoom/<id>/rows[0].fields"
    ]);
    expect(hits.every((h) => h.needle === CANARY)).toBe(true);
    // The doc decoder sees the room's checkpoint and rows together.
    const seen: number[] = [];
    scanDump(dump, [CANARY], (parts) => {
      seen.push(parts.length);
      return undefined;
    });
    expect(seen.sort()).toEqual([1, 1, 2]);
  });

  it("the production rooms have no dump path", async () => {
    const production = env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName("chat2/canary-prod"));
    expect((await production.fetch(`https://chat${CANARY_DUMP_PATH}`)).status).toBe(401);
    const trust = env.TRUST.get(env.TRUST.idFromName("canary-prod"));
    expect((await trust.fetch(`https://trust${CANARY_DUMP_PATH}`)).status).toBe(401);
  });
});
