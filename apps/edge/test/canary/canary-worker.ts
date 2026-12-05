/**
 * The canary Worker (docs/design/e2e-chats.md §14.3): the production Edge
 * (`src/index.ts`) plus one route, `GET /__canary/dump`, that returns every
 * Durable Object's storage and every R2 object as JSON. TEST ONLY, for
 * `wrangler dev -c test/canary/wrangler.jsonc` (`npm run dev:canary`); the
 * production build (`wrangler.jsonc`, main `src/index.ts`) never bundles it.
 *
 * Its Durable Object classes are canary-do.ts's: the production classes,
 * listed in R2 and answering an internal dump path. The route answers only
 * when `CANARY_DUMP` is `on` and `AUTH_MODE` is `dev`.
 *
 * Usage and the scan: scripts/canary-scan.mjs.
 */
import production, { APNsSender } from "../../src/index";
import { json } from "../../src/env";
import { collectDump, type CanaryEnv } from "./canary-do";

export { APNsSender };
export { BotRoom, ChatRoom, DeviceRoom, PushDevice, RegistryRoom, SessionRoom, TrustRoom } from "./canary-do";

export default {
  async fetch(request: Request, env: CanaryEnv): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/__canary/dump") {
      if (env.CANARY_DUMP !== "on" || env.AUTH_MODE !== "dev") return json({ error: "not_found" }, 404);
      if (request.method !== "GET") return json({ error: "method not allowed" }, 405);
      return json(await collectDump(env));
    }
    return production.fetch(request, env);
  }
} satisfies ExportedHandler<CanaryEnv>;
