import { defineConfig } from "vitest/config";
import { cloudflareTest } from "@cloudflare/vitest-pool-workers";

// Runtime-real test tier: runs inside actual workerd via
// @cloudflare/vitest-pool-workers, against a real SQLite-backed Durable
// Object, so platform limits like the ~2MB SQLITE_TOOBIG row cap are the
// runtime's own, not FakeSql constants. `npm run test:workerd`.
export default defineConfig({
  plugins: [
    cloudflareTest({
      main: "./test/workerd/fixture.ts",
      miniflare: {
        compatibilityDate: "2026-07-01",
        bindings: { AUTH_MODE: "dev" },
        durableObjects: {
          TEST_LOG: { className: "TestLogRoom", useSQLite: true },
          // The bot network rooms and the DeviceRoom they nudge, for the
          // cross-room BotRoom tests.
          BOT_ROOMS: { className: "BotRoom", useSQLite: true },
          DEVICE_ROOMS: { className: "DeviceRoom", useSQLite: true },
          TRUST: { className: "TrustRoom", useSQLite: true },
          // Chain-head pushes between the two rooms (T1): the production
          // binding names, which each room reads from its env.
          TRUST_ROOMS: { className: "TrustRoom", useSQLite: true },
          REGISTRY_ROOMS: { className: "RegistryRoom", useSQLite: true },
          // Deleted-chat wipes (cloud-delete.workerd.test.ts): the registry
          // calls real ChatRooms and deletes from a real R2 bucket.
          CHAT_ROOMS: { className: "ChatRoom", useSQLite: true },
          // The canary dump (canary-dump.workerd.test.ts).
          CANARY_CHAT_ROOMS: { className: "CanaryChatRoom", useSQLite: true },
          CANARY_REGISTRY_ROOMS: { className: "CanaryRegistryRoom", useSQLite: true }
        },
        r2Buckets: ["BLOBS"]
      }
    })
  ],
  test: {
    include: ["test/workerd/**/*.test.ts"]
  }
});
