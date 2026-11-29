import { describe, expect, it } from "vitest";
import { chatR2Keys, chatRoomNames, deleteChatR2 } from "../chat/chat-wipe";
import {
  cascadeHlc,
  chatTransition,
  DEFAULT_WIPE_GRACE_MS,
  EDGE_HLC_DEVICE,
  retryDelayMs,
  wipeGraceMs
} from "./chat-wipes";
import { applyOp, encodeHlc, type Row } from "./registry-core";

const live = (id: string, clocks: Record<string, string> = {}): Row => ({
  kind: "chats", id, seq: 1, deleted: false, fields: { id }, clocks
});
const tomb = (id: string, delHlc = encodeHlc(1, 0, "d")): Row => ({
  kind: "chats", id, seq: 2, deleted: true, delHlc, fields: {}, clocks: {}
});

describe("chat wipe policy", () => {
  it("reads the grace from CHAT_WIPE_GRACE_MS, defaulting to a day", () => {
    expect(wipeGraceMs(undefined)).toBe(DEFAULT_WIPE_GRACE_MS);
    expect(DEFAULT_WIPE_GRACE_MS).toBe(24 * 60 * 60 * 1000);
    expect(wipeGraceMs("5000")).toBe(5000);
    expect(wipeGraceMs("0")).toBe(0);
    for (const bad of ["", "-1", "1e3", "soon", "1.5"]) expect(wipeGraceMs(bad)).toBe(DEFAULT_WIPE_GRACE_MS);
  });

  it("backs off 15 min, 1 h, 6 h, then daily", () => {
    const minute = 60_000;
    expect([1, 2, 3, 4, 7].map(retryDelayMs)).toEqual([15 * minute, 60 * minute, 360 * minute, 1440 * minute, 1440 * minute]);
  });

  it("classifies chats row transitions and ignores other kinds", () => {
    expect(chatTransition(live("c"), tomb("c"))).toBe("deleted");
    expect(chatTransition(undefined, tomb("c"))).toBe("deleted"); // tombstone-on-missing, or after GC/reset
    expect(chatTransition(tomb("c"), tomb("c", encodeHlc(9, 0, "d")))).toBeUndefined(); // re-delete
    expect(chatTransition(tomb("c"), live("c"))).toBe("live"); // revive
    expect(chatTransition(undefined, live("c"))).toBe("live"); // create (or revive over a GC'd row)
    expect(chatTransition(live("c"), live("c"))).toBeUndefined();
    expect(chatTransition(undefined, { ...tomb("c"), kind: "sessions" })).toBeUndefined();
  });

  it("mints a cascade tombstone that beats every clock on the child rows", () => {
    const future = encodeHlc(Date.now() + 3_600_000, 7, "skewed-device");
    const child = live("child", { id: future, title: encodeHlc(5, 0, "d") });
    const session: Row = { kind: "sessions", id: "child", seq: 1, deleted: false, fields: {}, clocks: { status: encodeHlc(6, 0, "d") } };
    const hlc = cascadeHlc([child, session, undefined], Date.now());
    expect(hlc.endsWith(`-${EDGE_HLC_DEVICE}`)).toBe(true);
    expect(hlc > future).toBe(true);
    const { row, changed } = applyOp(child, { kind: "chats", id: "child", op: "delete", hlc });
    expect(changed).toBe(true);
    expect(row?.deleted).toBe(true);
    // Without skew the clock is simply now.
    expect(cascadeHlc([live("c", { id: encodeHlc(5, 0, "d") })], 1_000)).toBe(encodeHlc(1_000, 0, EDGE_HLC_DEVICE));
  });
});

/** In-memory R2 with the list/delete surface deleteChatR2 uses. */
const fakeBucket = (keys: string[], pageSize = 2) => {
  const store = new Set(keys);
  const deletes: string[][] = [];
  const bucket = {
    async list({ prefix, cursor }: { prefix: string; cursor?: string }) {
      const all = [...store].filter((key) => key.startsWith(prefix)).sort();
      const start = cursor ? Number(cursor) : 0;
      const page = all.slice(start, start + pageSize);
      const truncated = start + pageSize < all.length;
      return { objects: page.map((key) => ({ key })), truncated, ...(truncated ? { cursor: String(start + pageSize) } : {}) };
    },
    async delete(batch: string[]) {
      deletes.push(batch);
      for (const key of batch) store.delete(key);
    }
  };
  return { bucket: bucket as unknown as R2Bucket, store, deletes };
};

describe("deleteChatR2", () => {
  const doId = "a".repeat(64);
  const other = "b".repeat(64);

  it("deletes the backup, the confirmed legacy backup and every tool blob of the chat", async () => {
    const { bucket, store } = fakeBucket([
      chatR2Keys.backup(doId), chatR2Keys.backup(other),
      chatR2Keys.legacyBackup("c1"), chatR2Keys.legacyBackup("c2"),
      "blob/u/c1/tool-1", "blob/u/c1/tool-1.diff", "blob/u/c1/m1#c1", "blob/u/c10/tool-1",
      "blob/v/c1/tool-1", "backup/registry/x/latest.json"
    ]);
    const sent = await deleteChatR2(bucket, { doId, chatId: "c1", userId: "u", legacy: true });
    expect(sent).toBe(5);
    expect([...store].sort()).toEqual([
      chatR2Keys.backup(other), chatR2Keys.legacyBackup("c2"), "backup/registry/x/latest.json",
      "blob/u/c10/tool-1", "blob/v/c1/tool-1"
    ].sort());
  });

  it("deletes the backups of both rooms of an encrypted chat (docs/design/e2e-chats.md §5.4)", async () => {
    const e2e1 = "c".repeat(64);
    const { bucket, store } = fakeBucket([chatR2Keys.backup(doId), chatR2Keys.backup(e2e1), chatR2Keys.backup(other)]);
    expect(await deleteChatR2(bucket, { doIds: [doId, e2e1, "../x"] })).toBe(2);
    expect([...store]).toEqual([chatR2Keys.backup(other)]);
    expect(chatRoomNames("c1")).toEqual(["chat2/c1", "e2e1/c1"]);
  });

  it("keeps the legacy backup unless ownership is confirmed", async () => {
    const { bucket, store } = fakeBucket([chatR2Keys.legacyBackup("c1")]);
    await deleteChatR2(bucket, { doId, chatId: "c1", userId: "u" });
    expect(store.has(chatR2Keys.legacyBackup("c1"))).toBe(true);
  });

  it("never lists outside the chat's own prefixes", async () => {
    // A chat id naming another key family only ever reaches exact keys.
    const { bucket, store } = fakeBucket([chatR2Keys.backup(other), "backup/registry/x/latest.json"]);
    for (const chatId of ["chat2", "registry"]) {
      await deleteChatR2(bucket, { chatId, userId: "u", legacy: true });
    }
    // Ids outside ID_RE, and DO ids that aren't 64 hex chars, are ignored.
    const sent = await deleteChatR2(bucket, { doId: "../x", chatId: "a/b", userId: "u", legacy: true });
    expect(sent).toBe(0);
    expect(store.size).toBe(2);
  });

  it("batches large prefixes", async () => {
    const keys = Array.from({ length: 2_500 }, (_, i) => `blob/u/c1/tool-${i}`);
    const { bucket, store, deletes } = fakeBucket(keys, 1000);
    expect(await deleteChatR2(bucket, { chatId: "c1", userId: "u" })).toBe(2_500);
    expect(store.size).toBe(0);
    expect(deletes.map((batch) => batch.length)).toEqual([1000, 1000, 500]);
  });
});
