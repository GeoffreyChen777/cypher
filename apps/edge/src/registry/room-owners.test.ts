import { describe, expect, it } from "vitest";
import vectorFile from "../../../../protocol/vectors/room-owners-v1.json";
import { CHAT_ROOM_PREFIXES } from "../chat/chat-wipe";
import { KEPT_ROOM_KINDS, ROOM_OWNERS, roomDocIds } from "./room-owners";

// The shared table in protocol/vectors/room-owners-v1.json; the engine runs the
// same file (crates/proto/tests/room_owners_vectors.rs), and also checks that
// every registry row kind it declares is in `kinds` or `notRoomOwning`.

interface Vectors {
  roomPrefixes: string[];
  kinds: { kind: string; lifecycle: string; docs: { maxChars?: number; suffix?: string }[] }[];
  notRoomOwning: string[];
  docIds: { name: string; kind: string; id: string; docIds: string[] }[];
  memoryScopes: { storeId: string; archiveId: string }[];
}

const vectors = vectorFile as unknown as Vectors;

describe("room owners (shared vectors)", () => {
  it("is the vector file's table", () => {
    expect(ROOM_OWNERS).toEqual(vectors.kinds);
    expect(KEPT_ROOM_KINDS).toEqual(vectors.kinds.filter((k) => k.lifecycle === "kept").map((k) => k.kind));
    // Only chats follow the deferred-wipe lifecycle (registry/chat-wipes.ts).
    expect(vectors.kinds.filter((k) => k.lifecycle === "chat").map((k) => k.kind)).toEqual(["chats"]);
    for (const kind of vectors.notRoomOwning) expect(roomDocIds(kind, "x")).toEqual([]);
  });

  it("names each doc's rooms with every ChatRoom prefix", () => {
    expect([...CHAT_ROOM_PREFIXES]).toEqual(vectors.roomPrefixes);
  });

  it.each(vectors.docIds)("$name", (v) => {
    expect(roomDocIds(v.kind, v.id)).toEqual(v.docIds);
  });

  it("owns the memory store and archive ids the engine opens", () => {
    for (const v of vectors.memoryScopes) expect(roomDocIds("memoryStores", v.storeId)).toEqual([v.storeId, v.archiveId]);
  });
});
