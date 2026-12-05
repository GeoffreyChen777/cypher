import { DurableObject } from "cloudflare:workers";

export { BotRoom } from "../../src/bots/bot-room";
export { ChatRoom } from "../../src/chat/chat-room";
export { DeviceRoom } from "../../src/device/device-room";

/** Bare SQLite-backed DO; tests reach its real `ctx.storage.sql` via
 * `runInDurableObject` (the cloudflare-os TEST_OVERSEER pattern). */
export class TestLogRoom extends DurableObject {}

export { TrustRoom } from "../../src/trust/trust-room";
export { RegistryRoom } from "../../src/registry/registry-room";
// The canary check's dumpable rooms (test/canary/canary-do.ts).
export { ChatRoom as CanaryChatRoom, RegistryRoom as CanaryRegistryRoom } from "../canary/canary-do";

export default {
  fetch(): Response {
    return new Response("test fixture", { status: 404 });
  }
};
