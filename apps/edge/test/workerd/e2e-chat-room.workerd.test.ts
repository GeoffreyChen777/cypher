/**
 * ChatRoom modes for end-to-end encrypted chats (docs/design/e2e-chats.md
 * §5), on real workerd SQLite and R2.
 *
 * Why it matters: an `e2e1` room must never store plaintext, so it accepts
 * only envelopes on every write path; and the plaintext room of an encrypted
 * chat becomes a read-only stub that shipped clients show as a placeholder
 * without ever redialling or re-uploading their copy.
 *
 * What must stay true: in `e2e1` mode every row (WS push, `POST /rows`),
 * checkpoint and frontier that is not an envelope of the right kind is
 * refused, presence payloads are empty or kind 07, there are no sidecars;
 * installing a stub keeps the owner and `headSeq`, drops rows and blobs and
 * the alarm, deletes the room's R2 backup and the chat's tool-output blobs,
 * shows `stub: "e2e1"` in `state`, refuses pushes with `bad_push` + batch id
 * and every other write with 409.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { chatR2Keys } from "../../src/chat/chat-wipe";
import { decodeFrame, FRAME, type Frame } from "../../src/chat/chat-frames";
import { AUTH_USER_HEADER } from "../../src/env";
import { b64, chatSocket, envelope, plaintext, until } from "./e2e-support";

const USER = "alice";
const room = (name: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(name));
const call = (stub: DurableObjectStub, method: string, path: string, init: { body?: Uint8Array | string; headers?: Record<string, string>; user?: string } = {}) =>
  stub.fetch(`https://chat${path}`, {
    method,
    headers: { [AUTH_USER_HEADER]: init.user ?? USER, ...(init.headers ?? {}) },
    ...(init.body === undefined ? {} : { body: init.body })
  });

/** The length-prefixed frames of a `GET /rows` answer. */
const pulled = async (response: Response): Promise<Frame[]> => {
  const bytes = new Uint8Array(await response.arrayBuffer());
  const view = new DataView(bytes.buffer);
  const frames: Frame[] = [];
  for (let offset = 0; offset < bytes.length; ) {
    const length = view.getUint32(offset, true);
    frames.push(decodeFrame(bytes.subarray(offset + 4, offset + 4 + length))!);
    offset += 4 + length;
  }
  return frames;
};

describe("e2e1 room: envelopes only", () => {
  // As the Worker forwards them (room-routes.ts adds `mode=e2e1`).
  const name = "e2e1/enc-http";
  const stub = room(name);

  it("refuses every HTTP write that is not an envelope of the right kind", async () => {
    const row = (batch: string, body: Uint8Array) =>
      call(stub, "POST", `/rows?device=d1&batchId=${batch}&mode=e2e1`, { body });
    for (const [label, body, reason] of [
      ["a plaintext Loro update", plaintext(), "not_envelope"],
      ["a checkpoint envelope as a row", envelope("checkpoint"), "wrong_kind"],
      ["a truncated envelope", envelope("row").subarray(0, 40), "truncated"]
    ] as const) {
      const refused = await row(`b-${reason}`, body);
      expect(refused.status, label).toBe(400);
      expect(await refused.json(), label).toEqual({ error: "bad_push", reason, batchId: `b-${reason}` });
    }
    const ok = await row("b1", envelope("row"));
    expect(ok.status).toBe(200);
    expect(await ok.json()).toEqual({ batchId: "b1", seq: 1, dup: false });

    // Once claimed, the room stays e2e1 whatever the query says.
    const later = await call(stub, "POST", "/rows?device=d1&batchId=b2", { body: plaintext() });
    expect(later.status).toBe(400);

    const checkpoint = (body: Uint8Array, frontier: Uint8Array) =>
      call(stub, "POST", "/checkpoint?seqCovered=1&mode=e2e1", { body, headers: { "x-chat2-frontier": b64(frontier) } });
    expect(await (await checkpoint(plaintext(), envelope("frontier"))).json()).toEqual({ error: "bad_envelope", reason: "not_envelope" });
    expect(await (await checkpoint(envelope("checkpoint"), plaintext())).json()).toEqual({ error: "bad_envelope", reason: "not_envelope" });
    expect(await (await checkpoint(envelope("checkpoint"), new Uint8Array())).json()).toEqual({ error: "bad_envelope", reason: "not_envelope" });
    expect(await (await checkpoint(envelope("row"), envelope("frontier"))).json()).toEqual({ error: "bad_envelope", reason: "wrong_kind" });
    expect((await checkpoint(envelope("checkpoint"), envelope("frontier"))).status).toBe(200);

    for (const sidecar of ["/tail", "/diff"]) {
      const refused = await call(stub, "PUT", `${sidecar}?mode=e2e1`, { body: "{}" });
      expect(refused.status).toBe(400);
      expect(await refused.json()).toEqual({ error: "e2e1" });
    }
    const stats = (await (await call(stub, "GET", "/stats")).json()) as Record<string, unknown>;
    expect(stats).toMatchObject({ mode: "e2e1", headSeq: 1, checkpointSeq: 1, rowCount: 0 });
  });

  it("refuses non-envelope pushes on the socket with the batch id, relays only empty or kind-07 presence", async () => {
    const stub = room("e2e1/enc-ws");
    const a = await chatSocket(stub, "?chatId=enc-ws&device=da&mode=e2e1", USER);
    const b = await chatSocket(stub, "?chatId=enc-ws&device=db&mode=e2e1", USER);
    a.send(FRAME.hello, { cursor: 0, device: "da" });
    b.send(FRAME.hello, { cursor: 0, device: "db" });
    await a.next(FRAME.state);
    await b.next(FRAME.state);

    a.send(FRAME.push, { batchId: "plain-1" }, plaintext());
    const refused = await a.next(FRAME.error);
    expect(refused.header).toMatchObject({ code: "bad_push", batchId: "plain-1" });
    a.send(FRAME.push, { batchId: "frontier-1" }, envelope("frontier"));
    await until(() => a.frames.filter((f) => f.type === FRAME.error).length === 2);
    expect(a.frames.filter((f) => f.type === FRAME.error)[1]!.header).toMatchObject({ code: "bad_push", batchId: "frontier-1" });

    const sealed = envelope("row");
    a.send(FRAME.push, { batchId: "sealed-1" }, sealed);
    expect((await a.next(FRAME.ack)).header).toMatchObject({ batchId: "sealed-1", seq: 1 });
    const relayed = await b.next(FRAME.row);
    expect(relayed.payload).toEqual(sealed);

    a.send(FRAME.presence, { at: 1 }, plaintext("presence"));
    a.send(FRAME.presence, { at: 2 }, new Uint8Array());
    a.send(FRAME.presence, { at: 3 }, envelope("presence"));
    // Barrier, not a wait: one more presence, relayed to b after the three
    // above (one socket in, one socket out, in order); once b has it, b has
    // whatever of the three was relayed.
    a.send(FRAME.presence, { at: 4 }, envelope("presence"));
    await until(() => b.frames.some((f) => f.type === FRAME.presence && f.header.at === 4));
    expect(b.frames.filter((f) => f.type === FRAME.presence).map((f) => f.header.at)).toEqual([2, 3, 4]);

    const rows = await pulled(await call(stub, "GET", "/rows?after=0"));
    expect(rows.filter((f) => f.type === FRAME.row).map((f) => f.header.batchId)).toEqual(["sealed-1"]);
    a.close();
    b.close();
  });

  it("a reset empties the room; the next claim through the route is e2e1 again", async () => {
    const stub = room("e2e1/enc-reset");
    expect((await call(stub, "POST", "/rows?device=d&batchId=x&mode=e2e1", { body: envelope("row") })).status).toBe(200);
    expect((await call(stub, "POST", "/reset?mode=e2e1")).status).toBe(200);
    expect((await call(stub, "POST", "/rows?device=d&batchId=y&mode=e2e1", { body: plaintext() })).status).toBe(400);
    expect(await (await call(stub, "GET", "/stats")).json()).toMatchObject({ mode: "e2e1" });
  });

  it("a plaintext room is unchanged", async () => {
    const stub = room("chat2/plain");
    expect((await call(stub, "POST", "/rows?device=d&batchId=x", { body: plaintext() })).status).toBe(200);
    expect(await (await call(stub, "GET", "/stats")).json()).toMatchObject({ mode: "chat2", headSeq: 1 });
  });
});

describe("stub room", () => {
  const STUB = plaintext("加密聊天，更新 Cypher 后查看");
  const FRONTIER = plaintext("frontier");
  const install = (stub: DurableObjectStub, chatId: string, init: { user?: string; body?: Uint8Array; query?: string } = {}) =>
    call(stub, "POST", `/stub?chatId=${chatId}${init.query ?? ""}`, {
      body: init.body ?? STUB,
      headers: { "x-chat2-frontier": b64(FRONTIER) },
      ...(init.user ? { user: init.user } : {})
    });

  /** A chat2 room with three rows, a checkpoint, a sidecar and an alarm. */
  const seed = async (chatId: string) => {
    const stub = room(`chat2/${chatId}`);
    for (let i = 0; i < 3; i++) {
      expect((await call(stub, "POST", `/rows?device=d1&batchId=${chatId}-${i}`, { body: plaintext(`row ${i}`) })).status).toBe(200);
    }
    expect((await call(stub, "POST", "/checkpoint?seqCovered=1", { body: plaintext("snapshot"), headers: { "x-chat2-frontier": "" } })).status).toBe(200);
    expect((await call(stub, "PUT", "/tail", { body: "{\"tail\":1}" })).status).toBe(200);
    const doId = env.CHAT_ROOMS.idFromName(`chat2/${chatId}`).toString();
    const own = [chatR2Keys.backup(doId), chatR2Keys.legacyBackup(chatId), `blob/${USER}/${chatId}/tool-1`, `blob/${USER}/${chatId}/tool-2.diff`];
    const others = [`blob/${USER}/${chatId}x/tool-1`, `blob/bob/${chatId}/tool-1`, chatR2Keys.backup(env.CHAT_ROOMS.idFromName(`e2e1/${chatId}`).toString())];
    for (const key of [...own, ...others]) await env.BLOBS.put(key, "plaintext");
    return { stub, own, others };
  };
  const present = async (keys: string[]) => (await Promise.all(keys.map((key) => env.BLOBS.head(key)))).map((o) => o !== null);

  it("installs keeping owner and headSeq, and deletes rows, blobs, alarm, the R2 backup and tool blobs", async () => {
    const { stub, own, others } = await seed("stub-install");
    const installed = await install(stub, "stub-install");
    expect(installed.status).toBe(200);
    expect(await installed.json()).toEqual({ ok: true, headSeq: 3, r2Deleted: 4 });
    expect(await present(own)).toEqual(own.map(() => false));
    expect(await present(others)).toEqual(others.map(() => true));

    expect(await (await call(stub, "GET", "/stats")).json()).toMatchObject({
      mode: "stub", headSeq: 3, seqFloor: 3, checkpointSeq: 3, rowCount: 0, checkpointSize: STUB.byteLength
    });
    const checkpoint = await call(stub, "GET", "/checkpoint");
    expect(checkpoint.headers.get("x-chat2-checkpoint-seq")).toBe("3");
    expect(new Uint8Array(await checkpoint.arrayBuffer())).toEqual(STUB);
    expect((await call(stub, "GET", "/tail")).status).toBe(404);
    const frames = await pulled(await call(stub, "GET", "/rows?after=0"));
    expect(frames.map((f) => f.type)).toEqual([FRAME.state, FRAME.rowsDone]);
    expect(frames[0]!.header).toMatchObject({ headSeq: 3, checkpointSeq: 3, stub: "e2e1" });
    expect(frames[0]!.payload).toEqual(FRONTIER);
    await runInDurableObject(stub, async (_instance, state) => {
      expect(await state.storage.getAlarm()).toBeNull();
      const meta = Object.fromEntries([...state.storage.sql.exec("SELECT key, value FROM meta")].map((r) => [r.key, r.value]));
      expect(meta).toMatchObject({ owner: USER, mode: "stub", headSeq: "3" });
      expect(meta).not.toHaveProperty("pushOutcomes");
      expect([...state.storage.sql.exec("SELECT name FROM blobs ORDER BY name")].map((r) => r.name)).toEqual(["checkpoint", "checkpoint-frontier"]);
    });
  });

  it("answers hello with stub, refuses pushes with bad_push and the batch id, and every other write with 409", async () => {
    const { stub } = await seed("stub-refuse");
    const before = await chatSocket(stub, "?chatId=stub-refuse&device=old", USER);
    before.send(FRAME.hello, { cursor: 0, device: "old" });
    await before.next(FRAME.state);
    expect((await install(stub, "stub-refuse")).status).toBe(200);
    await until(() => before.closes.length > 0);
    expect(before.closes).toEqual([4410]);

    const shipped = await chatSocket(stub, "?chatId=stub-refuse&device=old", USER);
    shipped.send(FRAME.hello, { cursor: 3, device: "old" });
    expect((await shipped.next(FRAME.state)).header).toMatchObject({ headSeq: 3, stub: "e2e1" });
    shipped.send(FRAME.push, { batchId: "typed-on-old-phone" }, plaintext("secret"));
    expect((await shipped.next(FRAME.error)).header).toMatchObject({ code: "bad_push", batchId: "typed-on-old-phone" });
    shipped.close();

    expect(await (await call(stub, "POST", "/rows?device=old&batchId=b", { body: plaintext() })).json()).toEqual({ error: "stub" });
    for (const [method, path, body] of [
      ["POST", "/rows?device=old&batchId=b", plaintext()],
      ["POST", "/checkpoint?seqCovered=3", plaintext()],
      ["PUT", "/tail", "{}"],
      ["PUT", "/diff", "{}"],
      ["POST", "/reset", undefined]
    ] as const) {
      const refused = await call(stub, method, path, body === undefined ? {} : { body, headers: { "x-chat2-frontier": "" } });
      expect(refused.status, `${method} ${path}`).toBe(409);
    }
    expect(await (await call(stub, "GET", "/stats")).json()).toMatchObject({ headSeq: 3, rowCount: 0 });
  });

  it("posting again replaces the stub; another user, an e2e1 room, a wrong chat id or an envelope body are refused", async () => {
    const { stub } = await seed("stub-again");
    expect((await install(stub, "stub-again")).status).toBe(200);
    const second = plaintext("second stub");
    expect(await (await install(stub, "stub-again", { body: second })).json()).toMatchObject({ ok: true, headSeq: 3 });
    expect(new Uint8Array(await (await call(stub, "GET", "/checkpoint")).arrayBuffer())).toEqual(second);

    expect((await install(stub, "stub-again", { user: "mallory" })).status).toBe(403);
    expect((await install(stub, "other-chat")).status).toBe(400);
    expect(await (await install(stub, "stub-again", { body: envelope("checkpoint") })).json()).toEqual({ error: "stub_is_envelope" });
    const encrypted = room("e2e1/stub-again");
    expect((await call(encrypted, "POST", "/rows?device=d&batchId=x&mode=e2e1", { body: envelope("row") })).status).toBe(200);
    expect((await install(encrypted, "stub-again", { query: "&mode=e2e1" })).status).toBe(409);
  });

  it("a stub on an unclaimed room claims it at headSeq 0", async () => {
    const stub = room("chat2/stub-new");
    expect(await (await install(stub, "stub-new")).json()).toEqual({ ok: true, headSeq: 0, r2Deleted: 2 });
    expect(await (await call(stub, "GET", "/stats")).json()).toMatchObject({ mode: "stub", headSeq: 0, checkpointSeq: 0 });
    expect((await call(stub, "GET", "/stats", { user: "mallory" })).status).toBe(403);
  });
});
