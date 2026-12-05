/**
 * Which devices said hello, and with which caps (docs/design/e2e-chats.md
 * §8.2), on a RegistryRoom over real DO SQLite.
 *
 * Why it matters: iPhones write no `devices` row, so the readiness rule
 * ("every active device can read encrypted chats") rests on the hellos every
 * client sends. Shipped clients must keep getting the `state` they get today.
 *
 * What must stay true: each hello's device, time and caps land in
 * `device_seen` at most once an hour per device, at once when its caps
 * change; `state.clients` (devices seen in 90 days, at most 64, newest
 * first) goes only to hellos that declared `e2e1`.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Env } from "../../src/env";
import { helloCaps, RegistryRoom } from "../../src/registry/registry-room";
import { peer } from "./support";

const HOUR = 60 * 60 * 1000;
const DAY = 24 * HOUR;

let clock: ReturnType<typeof vi.spyOn> | undefined;
afterEach(() => {
  clock?.mockRestore();
  clock = undefined;
});

const withRoom = (name: string, body: (h: {
  hello: (device: string, caps?: unknown) => Promise<Record<string, unknown>>;
  seen: () => Record<string, unknown>[];
  writes: () => number;
  at: (ms: number) => void;
}) => Promise<void>) =>
  runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName(name)), async (_instance, state) => {
    const room = new RegistryRoom(state, { ...env, TRUST_ROOMS: undefined } as unknown as Env);
    clock = vi.spyOn(Date, "now");
    let writes = 0;
    const exec = state.storage.sql.exec.bind(state.storage.sql);
    vi.spyOn(state.storage.sql, "exec").mockImplementation(((query: string, ...args: unknown[]) => {
      if (/^INSERT INTO device_seen/.test(query)) writes++;
      return exec(query, ...(args as []));
    }) as typeof state.storage.sql.exec);
    await body({
      hello: async (device, caps) => {
        const socket = peer(device);
        await room.webSocketMessage(socket.ws, JSON.stringify({ t: "hello", cursor: null, device, ...(caps === undefined ? {} : { caps }) }));
        return JSON.parse(socket.frames.find((f) => JSON.parse(f).t === "state")!) as Record<string, unknown>;
      },
      seen: () => [...exec("SELECT device, at, caps FROM device_seen ORDER BY device")],
      writes: () => writes,
      at: (ms) => clock!.mockReturnValue(ms)
    });
  });

describe("device_seen", () => {
  it("records every hello, writes at most once an hour per device unless the caps change", async () => {
    await withRoom("seen-rate", async (h) => {
      const t0 = 1_800_000_000_000;
      h.at(t0);
      await h.hello("mac", ["trust"]);
      await h.hello("phone");
      expect(h.seen()).toEqual([
        { device: "mac", at: t0, caps: "[\"trust\"]" },
        { device: "phone", at: t0, caps: "[]" }
      ]);
      expect(h.writes()).toBe(2);

      h.at(t0 + HOUR - 1);
      await h.hello("mac", ["trust"]);
      await h.hello("phone", []);
      expect(h.writes()).toBe(2);

      // The phone updated: its new caps count at once.
      await h.hello("phone", ["trust", "e2e1"]);
      expect(h.writes()).toBe(3);
      expect(h.seen()[1]).toEqual({ device: "phone", at: t0 + HOUR - 1, caps: "[\"trust\",\"e2e1\"]" });

      h.at(t0 + HOUR);
      await h.hello("mac", ["trust"]);
      expect(h.writes()).toBe(4);
      expect(h.seen()[0]).toMatchObject({ at: t0 + HOUR });

      // A malformed device id is not recorded.
      await h.hello("bad id!", ["e2e1"]);
      expect(h.seen()).toHaveLength(2);
    });
  });

  it("serves state.clients only to e2e1 hellos: 90 days, newest first, at most 64", async () => {
    await withRoom("seen-clients", async (h) => {
      const t0 = 1_800_000_000_000;
      h.at(t0 - 91 * DAY);
      await h.hello("gone", ["trust"]);
      for (let i = 0; i < 70; i++) {
        h.at(t0 - (70 - i) * 1000);
        await h.hello(`dev-${String(i).padStart(2, "0")}`, ["trust"]);
      }
      h.at(t0);
      const plain = await h.hello("old-phone", ["trust"]);
      expect(plain).not.toHaveProperty("clients");
      const none = await h.hello("older-phone");
      expect(none).not.toHaveProperty("clients");

      const current = await h.hello("new-phone", ["trust", "e2e1"]);
      const clients = current.clients as { device: string; at: number; caps: string[] }[];
      expect(clients).toHaveLength(64);
      expect(clients[0]).toEqual({ device: "new-phone", at: t0, caps: ["trust", "e2e1"] });
      expect(clients.map((c) => c.device)).not.toContain("gone");
      expect(clients.map((c) => c.at)).toEqual([...clients.map((c) => c.at)].sort((a, b) => b - a));
    });
  });

  it("stores only well-shaped caps", () => {
    expect(helloCaps(["trust", "e2e1", "trust", "BAD", 7, "x".repeat(40), "ok-1"])).toEqual(["trust", "e2e1", "ok-1"]);
    expect(helloCaps("e2e1")).toEqual([]);
    expect(helloCaps(new Array(40).fill(0).map((_, i) => `c${i}`))).toHaveLength(16);
  });
});
