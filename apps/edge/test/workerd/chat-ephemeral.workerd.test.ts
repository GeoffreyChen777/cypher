/**
 * W3-4: ChatRoom `cap: "ephemeral"` (`FRAME.stream = 0x0c` & `FRAME.peers = 0x0d`).
 *
 * What must stay true:
 * - Only sockets declaring `caps: ["ephemeral"]` in `FRAME.hello` receive
 *   `ephemeral: true, peers, allEphemeral` in `FRAME.state` and `FRAME.peers`
 *   on peer join/leave. Legacy sockets receive the exact unchanged `state`
 *   header and NEVER receive `0x0c` (`stream`) or `0x0d` (`peers`).
 * - `FRAME.stream` relays opaque payloads to all OTHER ready `ephemeral`
 *   sockets with 0 SQLite writes, 0 `backupDirty`, 0 `outcomes`, and no `ack`.
 * - `FRAME.stream` is refused without `ephemeral` capability, in `stub` mode,
 *   when empty or > `MAX_ROW_BYTES`, and in `e2e1` mode when not a valid `"row"`
 *   envelope.
 * - Peer summary (`peers`, `allEphemeral`) counts distinct other ready devices
 *   from `ctx.getWebSockets()` attachments, surviving DO hibernation.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { ChatRoom } from "../../src/chat/chat-room";
import { decodeFrame, encodeFrame, FRAME, type Frame } from "../../src/chat/chat-frames";
import { MAX_ROW_BYTES } from "../../src/chat/chat-log";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { b64, chatSocket, envelope, plaintext, until } from "./e2e-support";

const USER = "alice";
const roomStub = (name: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(name));

/** Fake binary socket for direct `ChatRoom` tests (captures decoded binary frames). */
function binPeer(device: string, extra: Record<string, unknown> = {}) {
  let attachment: unknown = { userId: USER, device, ...extra };
  const frames: Frame[] = [];
  return {
    frames,
    ws: {
      deserializeAttachment: () => attachment,
      serializeAttachment: (v: unknown) => { attachment = v; },
      send: (data: string | ArrayBuffer) => {
        if (typeof data !== "string") {
          const decoded = decodeFrame(new Uint8Array(data));
          if (decoded) frames.push(decoded);
        }
      },
      close: () => {}
    } as unknown as WebSocket
  };
}

/** Count SQL writes on a DurableObjectState while exposing a live `sockets` list. */
function instrumentedState(state: DurableObjectState, getSockets: () => WebSocket[]) {
  let rowsWritten = 0;
  const sqlProxy = new Proxy(state.storage.sql, {
    get(target, key) {
      if (key === "exec") {
        return (query: string, ...params: SqlStorageValue[]) => {
          const cursor = target.exec(query, ...params);
          rowsWritten += cursor.rowsWritten;
          return cursor;
        };
      }
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const storage = new Proxy(state.storage, {
    get(target, key) {
      if (key === "sql") return sqlProxy;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const context = new Proxy(state, {
    get(target, key) {
      if (key === "storage") return storage;
      if (key === "getWebSockets") return getSockets;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  }) as DurableObjectState;
  return {
    context,
    takeWrites: () => {
      const n = rowsWritten;
      rowsWritten = 0;
      return n;
    }
  };
}

const binFrame = (type: (typeof FRAME)[keyof typeof FRAME], header: Record<string, unknown>, payload?: Uint8Array) =>
  encodeFrame(type, header, payload).buffer as ArrayBuffer;

describe("ChatRoom W3-4 ephemeral capability", () => {
  it("negotiates state fields, broadcasts FRAME.peers on join/leave, relays FRAME.stream, and isolates legacy sockets", async () => {
    const stub = roomStub("chat2/w34-ephemeral-ws");
    const a = await chatSocket(stub, "?chatId=w34-ephemeral-ws&device=dev-a", USER);
    const b = await chatSocket(stub, "?chatId=w34-ephemeral-ws&device=dev-b", USER);
    const legacy = await chatSocket(stub, "?chatId=w34-ephemeral-ws&device=dev-legacy", USER);

    try {
      // 1. First ephemeral peer joins alone: peers = 0, allEphemeral = true (vacuously).
      a.send(FRAME.hello, { cursor: 0, device: "dev-a", caps: ["ephemeral"] });
      const stateA = await a.next(FRAME.state);
      expect(stateA.header).toMatchObject({ ephemeral: true, peers: 0, allEphemeral: true });

      // 2. Second ephemeral peer joins: B gets peers = 1, allEphemeral = true; A gets FRAME.peers.
      b.send(FRAME.hello, { cursor: 0, device: "dev-b", caps: ["ephemeral"] });
      const stateB = await b.next(FRAME.state);
      expect(stateB.header).toMatchObject({ ephemeral: true, peers: 1, allEphemeral: true });
      const peersA1 = await a.next(FRAME.peers);
      expect(peersA1.header).toEqual({ allEphemeral: true, peers: 1 });

      // 3. Legacy peer joins (no caps): gets exact legacy state; A and B flip allEphemeral -> false.
      legacy.send(FRAME.hello, { cursor: 0, device: "dev-legacy" });
      const stateLegacy = await legacy.next(FRAME.state);
      expect(stateLegacy.header).not.toHaveProperty("ephemeral");
      expect(stateLegacy.header).not.toHaveProperty("peers");
      expect(stateLegacy.header).not.toHaveProperty("allEphemeral");

      await until(() => a.frames.filter(f => f.type === FRAME.peers).length === 2);
      await until(() => b.frames.filter(f => f.type === FRAME.peers).length === 1);
      expect(a.frames.filter(f => f.type === FRAME.peers).at(-1)!.header)
        .toEqual({ allEphemeral: false, peers: 2 });
      expect(b.frames.filter(f => f.type === FRAME.peers).at(-1)!.header)
        .toEqual({ allEphemeral: false, peers: 2 });

      // 4. FRAME.stream relays from A -> B with { device: "dev-a" }, NEVER to legacy, NO ack to A.
      const delta = plaintext("live token chunk");
      a.send(FRAME.stream, {}, delta);
      const streamedB = await b.next(FRAME.stream);
      expect(streamedB.header).toEqual({ device: "dev-a" });
      expect(streamedB.payload).toEqual(delta);

      // Probe barrier on A and legacy to prove A got no ack and legacy got neither stream nor peers.
      a.send(FRAME.probe, {});
      legacy.send(FRAME.probe, {});
      await a.next(FRAME.probeOk);
      await legacy.next(FRAME.probeOk);
      expect(a.frames.filter(f => f.type === FRAME.ack)).toEqual([]);
      expect(legacy.frames.filter(f => f.type === FRAME.stream || f.type === FRAME.peers)).toEqual([]);

      // Legacy socket sending FRAME.stream gets bad_stream error.
      legacy.send(FRAME.stream, {}, delta);
      const errLegacy = await legacy.next(FRAME.error);
      expect(errLegacy.header).toMatchObject({ code: "bad_stream" });

      // 5. Legacy peer leaves -> A and B flip back to { peers: 1, allEphemeral: true }.
      legacy.close();
      await until(() => a.frames.filter(f => f.type === FRAME.peers).length === 3);
      await until(() => b.frames.filter(f => f.type === FRAME.peers).length === 2);
      expect(a.frames.filter(f => f.type === FRAME.peers).at(-1)!.header)
        .toEqual({ allEphemeral: true, peers: 1 });
      expect(b.frames.filter(f => f.type === FRAME.peers).at(-1)!.header)
        .toEqual({ allEphemeral: true, peers: 1 });

      // 6. B leaves -> A sees { peers: 0, allEphemeral: true }.
      b.close();
      await until(() => a.frames.filter(f => f.type === FRAME.peers).length === 4);
      expect(a.frames.filter(f => f.type === FRAME.peers).at(-1)!.header)
        .toEqual({ allEphemeral: true, peers: 0 });

      // Room log stayed completely empty: 0 rows written, headSeq = 0, pushOutcomes = {}.
      const statsRes = await stub.fetch("https://chat/stats", { headers: { [AUTH_USER_HEADER]: USER } });
      expect(await statsRes.json()).toMatchObject({
        headSeq: 0, rowCount: 0, pushOutcomes: {}
      });
    } finally {
      a.close();
      b.close();
      legacy.close();
    }
  });

  it("incurs 0 SQLite writes on FRAME.stream, handles hibernation + same-device sockets, and enforces size limits", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w34-zero-writes")), async (_, state) => {
      const a1 = binPeer("dev-a");
      const a2 = binPeer("dev-a");
      const b = binPeer("dev-b");
      let sockets: WebSocket[] = [a1.ws, b.ws];
      const inst = instrumentedState(state, () => sockets);
      const room = new ChatRoom(inst.context, {} as Env);
      state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner', ?)", USER);

      await room.webSocketMessage(a1.ws, binFrame(FRAME.hello, { cursor: 0, device: "dev-a", caps: ["ephemeral"] }));
      await room.webSocketMessage(b.ws, binFrame(FRAME.hello, { cursor: 0, device: "dev-b", caps: ["ephemeral"] }));
      // Warm up cached mode, then reset counter.
      await room.webSocketMessage(a1.ws, binFrame(FRAME.stream, {}, new Uint8Array([1, 2, 3])));
      inst.takeWrites();

      // 10 stream frames: 0 SQLite writes, 0 rows, 0 backupDirty, 0 outcomes!
      for (let i = 0; i < 10; i++) {
        await room.webSocketMessage(a1.ws, binFrame(FRAME.stream, {}, new Uint8Array([i + 1, 9, 9])));
      }
      expect(inst.takeWrites()).toBe(0);
      expect(b.frames.filter(f => f.type === FRAME.stream)).toHaveLength(11);
      expect(a1.frames.filter(f => f.type === FRAME.ack)).toEqual([]);
      expect([...state.storage.sql.exec("SELECT value FROM meta WHERE key='backupDirty'")]).toEqual([]);

      // Empty and oversized stream payloads are rejected with errors (0 writes).
      await room.webSocketMessage(a1.ws, binFrame(FRAME.stream, {}, new Uint8Array(0)));
      expect(a1.frames.at(-1)).toMatchObject({ type: FRAME.error, header: { code: "bad_stream" } });
      await room.webSocketMessage(a1.ws, binFrame(FRAME.stream, {}, new Uint8Array(MAX_ROW_BYTES + 1)));
      expect(a1.frames.at(-1)).toMatchObject({ type: FRAME.error, header: { code: "too_large" } });
      expect(inst.takeWrites()).toBe(0);

      // Same-device sibling socket (dev-a) does not inflate B's peer count (stays 1).
      const bPeersBefore = b.frames.filter(f => f.type === FRAME.peers).length;
      sockets = [a1.ws, a2.ws, b.ws];
      await room.webSocketMessage(a2.ws, binFrame(FRAME.hello, { cursor: 0, device: "dev-a", caps: ["ephemeral"] }));
      expect(b.frames.filter(f => f.type === FRAME.peers).length).toBe(bPeersBefore);

      // Hibernation: fresh ChatRoom reconstructs peer view from attachments on disconnect.
      const afterHibernation = new ChatRoom(inst.context, {} as Env);
      sockets = [a2.ws, b.ws];
      await afterHibernation.webSocketClose(a1.ws);
      // B still has dev-a via a2 -> peers stays 1 (sent once after hibernation because cache was cold).
      expect(b.frames.filter(f => f.type === FRAME.peers).at(-1)!.header).toEqual({ allEphemeral: true, peers: 1 });
      sockets = [b.ws];
      await afterHibernation.webSocketClose(a2.ws);
      expect(b.frames.filter(f => f.type === FRAME.peers).at(-1)!.header).toEqual({ allEphemeral: true, peers: 0 });
    });
  });

  it("enforces e2e1 row envelope validation and refuses FRAME.stream in stub mode", async () => {
    // 1. e2e1 room validates FRAME.stream via refusal(payload, "row").
    const e2eStub = roomStub("e2e1/w34-e2e-stream");
    const a = await chatSocket(e2eStub, "?chatId=w34-e2e-stream&device=da&mode=e2e1", USER);
    const b = await chatSocket(e2eStub, "?chatId=w34-e2e-stream&device=db&mode=e2e1", USER);
    try {
      a.send(FRAME.hello, { cursor: 0, device: "da", caps: ["ephemeral"] });
      b.send(FRAME.hello, { cursor: 0, device: "db", caps: ["ephemeral"] });
      await a.next(FRAME.state);
      await b.next(FRAME.state);

      // Plaintext and wrong-kind envelope rejected with bad_stream.
      a.send(FRAME.stream, {}, plaintext("leaked"));
      expect((await a.next(FRAME.error)).header).toMatchObject({ code: "bad_stream" });
      a.send(FRAME.stream, {}, envelope("frontier"));
      await until(() => a.frames.filter(f => f.type === FRAME.error).length === 2);
      expect(a.frames.filter(f => f.type === FRAME.error)[1]!.header).toMatchObject({ code: "bad_stream" });

      // Valid kind="row" envelope relays cleanly with 0 stored rows.
      const sealed = envelope("row");
      a.send(FRAME.stream, {}, sealed);
      const got = await b.next(FRAME.stream);
      expect(got.header).toEqual({ device: "da" });
      expect(got.payload).toEqual(sealed);
      expect(b.frames.filter(f => f.type === FRAME.stream)).toHaveLength(1);
      const statsRes = await e2eStub.fetch("https://chat/stats", { headers: { [AUTH_USER_HEADER]: USER } });
      expect(await statsRes.json()).toMatchObject({ mode: "e2e1", headSeq: 0, rowCount: 0 });
    } finally {
      a.close();
      b.close();
    }

    // 2. Stub room refuses FRAME.stream with bad_stream.
    const stubChat = roomStub("chat2/w34-stub-stream");
    const installRes = await stubChat.fetch("https://chat/stub?chatId=w34-stub-stream", {
      method: "POST",
      headers: { [AUTH_USER_HEADER]: USER, "x-chat2-frontier": b64(plaintext("f")) },
      body: plaintext("stub body")
    });
    expect(installRes.status).toBe(200);
    const s = await chatSocket(stubChat, "?chatId=w34-stub-stream&device=ds", USER);
    try {
      s.send(FRAME.hello, { cursor: 0, device: "ds", caps: ["ephemeral"] });
      expect((await s.next(FRAME.state)).header).toMatchObject({ stub: "e2e1", ephemeral: true });
      s.send(FRAME.stream, {}, plaintext("nope"));
      expect((await s.next(FRAME.error)).header).toMatchObject({ code: "bad_stream" });
    } finally {
      s.close();
    }
  });
});
