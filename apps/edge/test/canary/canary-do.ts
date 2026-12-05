/**
 * The canary Durable Objects (docs/design/e2e-chats.md §14.3): each
 * production class plus two additions. On its first request it records its
 * id under `__canary/do/{class}/{id}` in R2 (a DO's storage can only fill
 * through a request, so this lists every DO that could hold anything), and
 * it answers the internal dump path. `collectDump` walks that list. TEST
 * ONLY: bundled by the canary Worker (canary-worker.ts) and the workerd
 * tests, never by the production Edge.
 */
import { BotRoom } from "../../src/bots/bot-room";
import { ChatRoom } from "../../src/chat/chat-room";
import { DeviceRoom } from "../../src/device/device-room";
import { AUTH_USER_HEADER, json, type Env } from "../../src/env";
import { SessionRoom } from "../../src/legacy/session-room";
import { PushDevice } from "../../src/notifications/push-device";
import { RegistryRoom } from "../../src/registry/registry-room";
import { TrustRoom } from "../../src/trust/trust-room";
import { CANARY_DUMP_PATH, CANARY_INDEX_PREFIX, dumpR2, dumpStorage, type CanaryDump, type DoDump } from "./canary-dump";

export interface CanaryEnv extends Env {
  CANARY_DUMP?: string;
  SESSION_ROOMS?: DurableObjectNamespace;
}

/** Class name → the binding that names its namespace (wrangler.jsonc). */
const BINDINGS: Record<string, keyof CanaryEnv> = {
  ChatRoom: "CHAT_ROOMS",
  RegistryRoom: "REGISTRY_ROOMS",
  DeviceRoom: "DEVICE_ROOMS",
  TrustRoom: "TRUST_ROOMS",
  BotRoom: "BOT_ROOMS",
  PushDevice: "PUSH_DEVICES",
  SessionRoom: "SESSION_ROOMS"
};

type DoClass = new (...args: any[]) => DurableObject;

const dumpable = <T extends DoClass>(Base: T, className: string) =>
  class extends Base {
    readonly canaryCtx: DurableObjectState;
    readonly canaryEnv: CanaryEnv;
    canaryRegistered = false;

        constructor(...args: any[]) {
      super(...args);
      this.canaryCtx = args[0] as DurableObjectState;
      this.canaryEnv = args[1] as CanaryEnv;
    }

    override async fetch(request: Request): Promise<Response> {
      const url = new URL(request.url);
      // Room-to-room only, like the production internal paths.
      if (url.pathname === CANARY_DUMP_PATH && !request.headers.get(AUTH_USER_HEADER)) {
        return json(await dumpStorage(this.canaryCtx, className));
      }
      if (!this.canaryRegistered) {
        this.canaryRegistered = true;
        await this.canaryEnv.BLOBS.put(`${CANARY_INDEX_PREFIX}${className}/${this.canaryCtx.id.toString()}`, "");
      }
      return super.fetch!(request);
    }
  };

// Exported under the production class names, so test/canary/wrangler.jsonc
// binds them exactly as wrangler.jsonc binds the originals.
const CanaryChatRoom = dumpable(ChatRoom, "ChatRoom");
const CanaryRegistryRoom = dumpable(RegistryRoom, "RegistryRoom");
const CanaryDeviceRoom = dumpable(DeviceRoom, "DeviceRoom");
const CanaryTrustRoom = dumpable(TrustRoom, "TrustRoom");
const CanaryBotRoom = dumpable(BotRoom, "BotRoom");
const CanaryPushDevice = dumpable(PushDevice, "PushDevice");
const CanarySessionRoom = dumpable(SessionRoom, "SessionRoom");
export {
  CanaryBotRoom as BotRoom,
  CanaryChatRoom as ChatRoom,
  CanaryDeviceRoom as DeviceRoom,
  CanaryPushDevice as PushDevice,
  CanaryRegistryRoom as RegistryRoom,
  CanarySessionRoom as SessionRoom,
  CanaryTrustRoom as TrustRoom
};

/** Every registered DO's dump plus every R2 object. */
export const collectDump = async (env: CanaryEnv): Promise<CanaryDump> => {
  const durableObjects: DoDump[] = [];
  let cursor: string | undefined;
  do {
    const page = await env.BLOBS.list({ prefix: CANARY_INDEX_PREFIX, limit: 1000, ...(cursor ? { cursor } : {}) });
    for (const object of page.objects) {
      const [className, id] = object.key.slice(CANARY_INDEX_PREFIX.length).split("/");
      const binding = className ? BINDINGS[className] : undefined;
      const ns = binding ? (env[binding] as DurableObjectNamespace | undefined) : undefined;
      if (!ns || !id) continue;
      const response = await ns.get(ns.idFromString(id)).fetch(`https://canary${CANARY_DUMP_PATH}`);
      if (!response.ok) throw new Error(`${className}/${id}: dump status ${response.status}`);
      durableObjects.push((await response.json()) as DoDump);
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor !== undefined);
  return { at: Date.now(), durableObjects, r2: await dumpR2(env.BLOBS) };
};

