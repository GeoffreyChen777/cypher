/**
 * Helpers for the end-to-end encryption tests (docs/design/e2e-chats.md):
 * envelope-shaped bytes (the Edge checks only the 28-byte header), chat
 * frames over a real ChatRoom socket, and Ed25519 signing with the shared
 * vectors' device keys (protocol/vectors/e2e-keys-v1.json) so tests can
 * write records the vectors don't hold.
 */
import { expect } from "vitest";
import keys from "../../../../protocol/vectors/e2e-keys-v1.json";
import { decodeFrame, encodeFrame, FRAME, type Frame } from "../../src/chat/chat-frames";
import { KIND, type Kind } from "../../src/e2e/e2e-records";
import { AUTH_USER_HEADER } from "../../src/env";
import { toHex } from "../../src/trust/trust-chain";

/** Bytes with a valid envelope header of `kind` and `body` bytes of
 * "ciphertext" (≥ 16: the tag). */
export const envelope = (kind: Kind, body = 32): Uint8Array => {
  const out = new Uint8Array(28 + Math.max(16, body));
  out.set([0x43, 0x59, 0x45, 0x31, 1, KIND[kind], 1, 0]);
  crypto.getRandomValues(out.subarray(8));
  return out;
};

/** A plaintext Loro-update-like blob: what a shipped client pushes. */
export const plaintext = (text = "hello"): Uint8Array => new TextEncoder().encode(`\u0000loro ${text}`);

export const b64 = (bytes: Uint8Array): string => btoa(String.fromCharCode(...bytes));

export const until = async (check: () => boolean, tries = 200): Promise<void> => {
  for (let i = 0; i < tries && !check(); i++) await new Promise((r) => setTimeout(r, 10));
  expect(check()).toBe(true);
};

/** A ChatRoom socket speaking chat frames. */
export const chatSocket = async (stub: DurableObjectStub, query: string, user: string) => {
  const response = await stub.fetch(`https://chat/ws${query}`, {
    headers: { Upgrade: "websocket", [AUTH_USER_HEADER]: user }
  });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  const frames: Frame[] = [];
  const closes: number[] = [];
  // Binary frames arrive as an ArrayBuffer or a Blob, by compatibility date;
  // the chain keeps Blob reads in arrival order.
  let reading = Promise.resolve();
  ws.addEventListener("message", (event) => {
    const data: unknown = event.data;
    if (typeof data === "string") return;
    reading = reading.then(async () => {
      const frame = decodeFrame(new Uint8Array(data instanceof Blob ? await data.arrayBuffer() : (data as ArrayBuffer)));
      if (frame) frames.push(frame);
    });
  });
  ws.addEventListener("close", (event) => {
    closes.push(event.code);
  });
  ws.accept();
  const send = (type: (typeof FRAME)[keyof typeof FRAME], header: Record<string, unknown>, payload?: Uint8Array) => {
    const frame = encodeFrame(type, header, payload);
    ws.send(frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength) as ArrayBuffer);
  };
  const next = async (type: number, from = 0): Promise<Frame> => {
    await until(() => frames.slice(from).some((f) => f.type === type));
    return frames.slice(from).find((f) => f.type === type)!;
  };
  return { ws, frames, closes, send, next, close: () => ws.close(1000, "bye") };
};

// ── signing with the vector devices ─────────────────────────────────────

type DeviceName = "device-a" | "device-b" | "ios-3fa94c21" | "device-r" | "device-x";

const fromHex = (hex: string): Uint8Array => Uint8Array.from(hex.match(/../g)!.map((h) => parseInt(h, 16)));
const b64url = (bytes: Uint8Array): string => btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

export const device = (id: DeviceName) => keys.devices.find((d) => d.id === id)!;

/** Ed25519 signature (hex) by a vector device over `bytes`. */
export const sign = async (id: DeviceName, bytes: Uint8Array): Promise<string> => {
  const d = device(id);
  const key = await crypto.subtle.importKey(
    "jwk",
    { kty: "OKP", crv: "Ed25519", d: b64url(fromHex(d.signSecret)), x: b64url(fromHex(d.public.signPub)) },
    { name: "Ed25519" },
    false,
    ["sign"]
  );
  return toHex(new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, key, bytes)));
};

export const randomHex = (bytes: number): string => toHex(crypto.getRandomValues(new Uint8Array(bytes)));
export const randomB64url = (bytes: number): string => b64url(crypto.getRandomValues(new Uint8Array(bytes)));
