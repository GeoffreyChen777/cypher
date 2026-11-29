import { describe, expect, it } from "vitest";
import { AUTH_USER_HEADER } from "./env";
import { forward, MAX_FORWARD_BODY_BYTES } from "./router";

/** A namespace whose room answers 403 without reading the body, as a
 * ChatRoom does to a user who doesn't own it. */
const refusingRoom = () => {
  const seen: { user: string | null; streamed: boolean }[] = [];
  const ns = {
    idFromName: (name: string) => name,
    get: () => ({
      async fetch(request: Request) {
        seen.push({
          user: request.headers.get(AUTH_USER_HEADER),
          streamed: request.body !== null && !request.bodyUsed
        });
        return Response.json({ error: "forbidden" }, { status: 403 });
      }
    })
  } as unknown as DurableObjectNamespace;
  return { ns, seen };
};

describe("forward", () => {
  // `wrangler dev` died with "Can't read from request stream after response
  // has been sent" right after a room answered 403 to a streamed POST: the
  // Worker was still pumping the client's body into the finished subrequest.
  it("reads the whole body before the room answers, so nothing reads it after", async () => {
    const { ns, seen } = refusingRoom();
    let pulls = 0;
    const chunk = new Uint8Array(64 * 1024);
    const body = new ReadableStream<Uint8Array>({
      pull(controller) {
        pulls += 1;
        if (pulls > 10) controller.close();
        else controller.enqueue(chunk);
      }
    });
    const request = new Request("https://edge/e2e1/c1/rows?batchId=b", {
      method: "POST",
      body,
      // @ts-expect-error -- Node's fetch needs it for a stream body.
      duplex: "half"
    });
    const response = await forward(ns, "e2e1/c1", request, "mallory", "/rows", "?batchId=b");
    expect(response.status).toBe(403);
    expect(request.bodyUsed).toBe(true);
    expect(pulls).toBe(11);
    expect(seen).toHaveLength(1);
    expect(seen[0]!.user).toBe("mallory");
  });

  it("refuses an oversized body without reading or forwarding it", async () => {
    const { ns, seen } = refusingRoom();
    const request = new Request("https://edge/chat2/c1/checkpoint", {
      method: "POST",
      body: "x",
      headers: { "content-length": String(MAX_FORWARD_BODY_BYTES + 1) }
    });
    const response = await forward(ns, "chat2/c1", request, "alice", "/checkpoint");
    expect(response.status).toBe(413);
    expect(seen).toHaveLength(0);
  });

  it("forwards bodiless requests untouched", async () => {
    const { ns, seen } = refusingRoom();
    const response = await forward(ns, "chat2/c1", new Request("https://edge/chat2/c1/stats"), "alice", "/stats");
    expect(response.status).toBe(403);
    expect(seen[0]!.streamed).toBe(false);
  });
});
