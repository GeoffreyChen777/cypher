/// <reference types="@cloudflare/vitest-pool-workers" />

declare global {
  namespace Cloudflare {
    interface Env {
      TEST_LOG: DurableObjectNamespace;
      BOT_ROOMS: DurableObjectNamespace;
      DEVICE_ROOMS: DurableObjectNamespace;
      AUTH_MODE: string;
      TRUST: DurableObjectNamespace;
      TRUST_ROOMS: DurableObjectNamespace;
      REGISTRY_ROOMS: DurableObjectNamespace;
      CHAT_ROOMS: DurableObjectNamespace;
      CANARY_CHAT_ROOMS: DurableObjectNamespace;
      CANARY_REGISTRY_ROOMS: DurableObjectNamespace;
      BLOBS: R2Bucket;
    }
  }
}

export {};
