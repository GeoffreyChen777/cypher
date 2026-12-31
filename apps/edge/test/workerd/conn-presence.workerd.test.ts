/**
 * W3-5: RegistryRoom `cap: "conn_presence"`.
 *
 * What must stay true:
 * - Only sockets declaring `caps: ["conn_presence"]` in `hello` receive
 *   `connPresence: true, legacyPeers` in `state`, `{ t: "presence_gone" }`,
 *   and `{ t: "presence_mode" }`.
 * - Legacy sockets (without `conn_presence`) receive the exact unchanged
 *   `state` shape and NEVER receive `presence_gone`, `presence_mode`, or any
 *   unknown frame type `t` (shipped Rust/iOS clients redial on unknown `t`).
 * - Across DO hibernation, connected `conn_presence` devices are reconstructed
 *   as live/fresh in `state.presence` and `GET /rows` from `ctx.getWebSockets()`
 *   attachments.
 * - On disconnect, `presence_gone` is emitted only when the device's last ready
 *   socket closes, and `presence_mode` updates whenever a remaining
 *   `conn_presence` socket's `legacyPeers` flips.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { RegistryRoom } from "../../src/registry/registry-room";
import { bump, until } from "./e2e-support";
import { peer } from "./support";

const ENV = { NOTIFICATIONS_ENABLED: "false" } as Env;

const parseFrames = (frames: string[]) => frames.map(f => JSON.parse(f) as Record<string, unknown>);

const withSockets = (state: DurableObjectState, getSockets: () => WebSocket[]): DurableObjectState =>
  new Proxy(state, {
    get(target, key) {
      if (key === "getWebSockets") return getSockets;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  }) as DurableObjectState;

describe("RegistryRoom W3-5 conn_presence", () => {
  it("reconstructs live presence across DO hibernation and handles dual-socket disconnect + legacyPeers flips", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w35-hibernation")), async (_, state) => {
      const t0 = 1_800_000_000_000;
      const clock = vi.spyOn(Date, "now").mockReturnValue(t0);
      const a1 = peer("dev-a");
      const a2 = peer("dev-a");
      const b = peer("dev-b");
      const legacy = peer("dev-legacy");
      let sockets: WebSocket[] = [a1.ws];
      const ctx = withSockets(state, () => sockets);

      try {
        const first = new RegistryRoom(ctx, ENV);
        await first.webSocketMessage(a1.ws, JSON.stringify({
          t: "hello", cursor: null, device: "dev-a", caps: ["trust", "conn_presence"]
        }));
        const stateA1 = parseFrames(a1.frames).find(f => f.t === "state")!;
        expect(stateA1).toMatchObject({ connPresence: true, legacyPeers: false });
        expect((stateA1.presence as Record<string, number>)["dev-a"]).toBe(t0);

        // Simulate DO hibernation 10 minutes later (in-memory `this.presence` is empty).
        const t1 = t0 + 600_000;
        clock.mockReturnValue(t1);
        const second = new RegistryRoom(ctx, ENV);
        sockets = [a1.ws, b.ws];
        await second.webSocketMessage(b.ws, JSON.stringify({
          t: "hello", cursor: null, device: "dev-b", caps: ["conn_presence"]
        }));
        const stateB = parseFrames(b.frames).find(f => f.t === "state")!;
        expect(stateB).toMatchObject({ connPresence: true, legacyPeers: false });
        // dev-a was reconstructed live/fresh from its WS attachment even 10 min after hibernation!
        expect((stateB.presence as Record<string, number>)["dev-a"]).toBe(t1);
        expect((stateB.presence as Record<string, number>)["dev-b"]).toBe(t1);

        // GET /rows also reflects the reconstructed live presence.
        const rowsRes = await second.fetch(new Request("https://registry/rows", {
          headers: { [AUTH_USER_HEADER]: "u" }
        }));
        expect(((await rowsRes.json()) as { presence: Record<string, number> }).presence["dev-a"]).toBe(t1);

        // Legacy device joins -> legacy gets exact unchanged state; A and B flip legacyPeers -> true.
        sockets = [a1.ws, b.ws, legacy.ws];
        await second.webSocketMessage(legacy.ws, JSON.stringify({
          t: "hello", cursor: null, device: "dev-legacy", caps: ["trust"]
        }));
        const stateLeg = parseFrames(legacy.frames).find(f => f.t === "state")!;
        expect(stateLeg).not.toHaveProperty("connPresence");
        expect(stateLeg).not.toHaveProperty("legacyPeers");
        expect(parseFrames(a1.frames).filter(f => f.t === "presence_mode").at(-1))
          .toEqual({ t: "presence_mode", legacyPeers: true });
        expect(parseFrames(b.frames).filter(f => f.t === "presence_mode").at(-1))
          .toEqual({ t: "presence_mode", legacyPeers: true });

        // Second socket for dev-a joins; closing a1 must NOT emit presence_gone for dev-a.
        sockets = [a1.ws, a2.ws, b.ws, legacy.ws];
        await second.webSocketMessage(a2.ws, JSON.stringify({
          t: "hello", cursor: null, device: "dev-a", caps: ["conn_presence"]
        }));
        const bGoneBefore = parseFrames(b.frames).filter(f => f.t === "presence_gone").length;
        sockets = [a2.ws, b.ws, legacy.ws];
        await second.webSocketClose(a1.ws);
        expect(parseFrames(b.frames).filter(f => f.t === "presence_gone").length).toBe(bGoneBefore);

        // Closing dev-a's last socket (a2) emits presence_gone ONLY to conn_presence sockets.
        const t2 = t1 + 5_000;
        clock.mockReturnValue(t2);
        sockets = [b.ws, legacy.ws];
        await second.webSocketClose(a2.ws);
        expect(parseFrames(b.frames).filter(f => f.t === "presence_gone").at(-1))
          .toEqual({ t: "presence_gone", device: "dev-a", at: t2 });

        // Closing legacy emits presence_gone AND flips B's legacyPeers back to false.
        const t3 = t2 + 5_000;
        clock.mockReturnValue(t3);
        sockets = [b.ws];
        await second.webSocketClose(legacy.ws);
        expect(parseFrames(b.frames).filter(f => f.t === "presence_gone").at(-1))
          .toEqual({ t: "presence_gone", device: "dev-legacy", at: t3 });
        expect(parseFrames(b.frames).filter(f => f.t === "presence_mode").at(-1))
          .toEqual({ t: "presence_mode", legacyPeers: false });

        // Legacy socket NEVER received any presence_gone or presence_mode frame.
        expect(parseFrames(legacy.frames).filter(f => f.t === "presence_gone" || f.t === "presence_mode"))
          .toEqual([]);
      } finally {
        clock.mockRestore();
      }
    });
  });

  it("works end-to-end over real RegistryRoom WebSocket upgrades with strict legacy isolation", async () => {
    const stub = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName("reg1/org-w35/user-w35"));
    const join = async (device: string, caps: string[]) => {
      const response = await stub.fetch(`https://registry/ws?org=org-w35&device=${device}`, {
        headers: { Upgrade: "websocket", [AUTH_USER_HEADER]: "user-w35" }
      });
      expect(response.status).toBe(101);
      const ws = response.webSocket!;
      const frames: Record<string, unknown>[] = [];
      ws.addEventListener("message", event => {
        frames.push(JSON.parse(event.data as string) as Record<string, unknown>);
        bump();
      });
      ws.accept();
      ws.send(JSON.stringify({ t: "hello", cursor: null, device, caps }));
      await until(() => frames.some(f => f.t === "state"));
      return {
        ws,
        frames,
        send: (frame: Record<string, unknown>) => ws.send(JSON.stringify(frame)),
        close: () => ws.close(1000, "done")
      };
    };

    const a = await join("mac-a", ["trust", "conn_presence"]);
    const b = await join("mac-b", ["trust", "conn_presence"]);
    const legacy = await join("old-mac", ["trust"]);

    try {
      expect(a.frames.find(f => f.t === "state")).toMatchObject({ connPresence: true, legacyPeers: false });
      expect(b.frames.find(f => f.t === "state")).toMatchObject({ connPresence: true, legacyPeers: false });
      const legacyState = legacy.frames.find(f => f.t === "state")!;
      expect(legacyState).not.toHaveProperty("connPresence");
      expect(legacyState).not.toHaveProperty("legacyPeers");

      // Both conn_presence sockets saw legacy join and flipped legacyPeers -> true.
      await until(() => a.frames.some(f => f.t === "presence_mode" && f.legacyPeers === true));
      await until(() => b.frames.some(f => f.t === "presence_mode" && f.legacyPeers === true));

      // B disconnects -> A receives presence_gone for mac-b; legacy receives nothing unknown.
      b.close();
      await until(() => a.frames.some(f => f.t === "presence_gone" && f.device === "mac-b"));

      // Probe barrier on legacy proves no unknown frame arrived before probe-ok.
      legacy.send({ t: "probe" });
      await until(() => legacy.frames.some(f => f.t === "probe-ok"));
      expect(legacy.frames.filter(f => f.t === "presence_gone" || f.t === "presence_mode")).toEqual([]);

      // Legacy disconnects -> A receives presence_gone for old-mac and legacyPeers -> false.
      legacy.close();
      await until(() => a.frames.some(f => f.t === "presence_gone" && f.device === "old-mac"));
      await until(() => a.frames.some(f => f.t === "presence_mode" && f.legacyPeers === false));
    } finally {
      a.close();
      b.close();
      legacy.close();
    }
  });
});
