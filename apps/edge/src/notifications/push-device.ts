/** Global token ownership: stale per-user rooms cannot deliver after logout
 * or account switching. Registration/send are internal; public revocation
 * requires the exact opaque lease capability. */
import type { Env } from "../env";
import { type PushMessage, validBadge, type BadgeSnapshot } from "./apns";
import {
  notificationJSON as json, object, identifier, readNotificationJSON,
  NOTIFICATION_EVENT_KINDS, NOTIFICATION_ITEM_KINDS, NOTIFICATION_SOURCE_KINDS,
  PROJECT_NAME_MAX_CHARS
} from "./notifications-model";
import { ID_RE } from "../identifiers";

/** A notification's extra Phase 1 & workspace fields, when present, must
 * match the closed enums and plain-id / sanitized-projectName bounds. */
function validAlertFields(message: PushMessage): boolean {
  if (message.kind === "badge") return true;
  const id = (value: unknown) => value === undefined || (typeof value === "string" && ID_RE.test(value));
  const validEventKind = message.eventKind === undefined ||
    NOTIFICATION_EVENT_KINDS.includes(message.eventKind);
  const validSourceKind = message.sourceKind === undefined ||
    NOTIFICATION_SOURCE_KINDS.includes(message.sourceKind);
  const validProjectName = message.projectName === undefined ||
    (message.workspaceId === undefined &&
      typeof message.projectName === "string" &&
      message.projectName.length > 0 &&
      [...message.projectName].length <= PROJECT_NAME_MAX_CHARS);
  return id(message.workspaceId) && id(message.itemId) &&
    validEventKind && validSourceKind && validProjectName &&
    (message.itemKind === undefined || NOTIFICATION_ITEM_KINDS.includes(message.itemKind)) &&
    (message.itemKind === undefined) === (message.itemId === undefined);
}

interface Registration {
  scope: string; installationId: string; epoch: number; lease: string; active: boolean;
  token: string; environment: "development" | "production"; retired: string[];
}

const DELIVERY_TTL_MS = 86_400_000;
const DELIVERY_INFLIGHT_MS = 20_000;
const MAX_DELIVERIES = 512;

export class PushDevice implements DurableObject {
  /** Bounded in-memory delivery dedupe (`message.id -> { state, at }`, cap 512,
   * 24h TTL). Moving `delivery:*` out of DO storage cuts 2 writes + 1 list +
   * 1 delete per `/send` while APNs collapse-id + iOS seen-event cache cover
   * rare cross-hibernation retries (W3-3). */
  private readonly deliveries = new Map<string, { state: string; at: number }>();

  constructor(private ctx: DurableObjectState, private env: Env) {}

  private getDelivery(id: string, now: number): { state: string; at: number } | undefined {
    const entry = this.deliveries.get(id);
    if (!entry) return undefined;
    if (now - entry.at >= DELIVERY_TTL_MS) {
      this.deliveries.delete(id);
      return undefined;
    }
    return entry;
  }

  private setDelivery(id: string, state: string, now: number): void {
    // Refresh insertion order so cap eviction always drops the oldest entries.
    this.deliveries.delete(id);
    this.deliveries.set(id, { state, at: now });
    const cutoff = now - DELIVERY_TTL_MS;
    for (const [key, entry] of this.deliveries) {
      if (entry.at < cutoff) this.deliveries.delete(key);
    }
    while (this.deliveries.size > MAX_DELIVERIES) {
      const oldest = this.deliveries.keys().next().value;
      if (oldest === undefined) break;
      this.deliveries.delete(oldest);
    }
  }
  fetch(request: Request): Promise<Response> {
    // Do not hold blockConcurrencyWhile across Apple's external fetch:
    // Cloudflare can suspend outbound I/O while a DO input gate is held,
    // turning every APNs request into the exact 10s timeout. Delivery state
    // and the lease check below still make concurrent sends safe.
    if (new URL(request.url).pathname === "/send") return this.handle(request);
    return this.ctx.blockConcurrencyWhile(() => this.handle(request));
  }
  private async handle(request: Request): Promise<Response> {
    let body: Record<string, unknown>;
    try { body = object(await readNotificationJSON(request)); } catch { return json({ error: "invalid" }, 400); }
    if (request.method !== "POST" || typeof body.scope !== "string" || !/^[a-f0-9]{64}$/.test(body.scope)) {
      return json({ error: "invalid" }, 400);
    }
    const path = new URL(request.url).pathname;
    const current = await this.ctx.storage.get<Registration>("registration");
    if (path === "/register") {
      try {
        const installationId = identifier(body.installationId);
        const epoch = body.epoch;
        if (typeof epoch !== "number" || !Number.isSafeInteger(epoch) || epoch < 1 ||
            typeof body.token !== "string" || !/^(?:[a-f0-9]{2}){16,128}$/.test(body.token) ||
            typeof body.environment !== "string" || !["development", "production"].includes(body.environment)) throw new Error();
        if (current?.retired.includes(installationId) ||
            await this.ctx.storage.get<boolean>(`retired:${installationId}`)) return json({ error: "stale" }, 409);
        if (current?.installationId === installationId) {
          if (epoch < current.epoch || (epoch === current.epoch &&
              (current.scope !== body.scope || !current.active))) return json({ error: "stale" }, 409);
          if (epoch === current.epoch) return json({ lease: current.lease });
        }
        const registration: Registration = {
          scope: body.scope, installationId, epoch, token: String(body.token),
          environment: body.environment as Registration["environment"], active: true,
          lease: crypto.randomUUID(), retired: current?.retired ?? []
        };
        // Security watermarks must not age out: otherwise an old installation
        // could reclaim a token after enough subsequent reinstallations.
        await this.ctx.storage.put({
          registration,
          ...(current && current.installationId !== installationId
            ? { [`retired:${current.installationId}`]: true } : {})
        });
        return json({ lease: registration.lease });
      } catch { return json({ error: "invalid" }, 400); }
    }
    if (!current || current.scope !== body.scope || current.lease !== body.lease || !current.active) {
      return json({ permanent: true });
    }
    if (path === "/unregister") {
      if (typeof body.epoch !== "number" || !Number.isSafeInteger(body.epoch) || body.epoch <= current.epoch) {
        return json({ error: "stale" }, 409);
      }
      await this.ctx.storage.put("registration", { ...current, token: "", active: false, epoch: body.epoch });
      return json({ ok: true });
    }
    if (path !== "/send") return json({ error: "not found" }, 404);
    let message = body.message as PushMessage | undefined;
    if (!message || message.scope !== current.scope || !/^[a-f0-9-]{36}$/.test(message.id) ||
        !["completed", "failed", "input", "badge"].includes(message.kind) ||
        ((message.kind === "badge" || message.badgeCount !== undefined || message.badgeRevision !== undefined) &&
          !validBadge(message)) || !validAlertFields(message)) return json({ error: "invalid" }, 400);
    const now = Date.now();
    const previous = this.getDelivery(message.id, now);
    if (previous?.state === "sent") return json({ sent: true });
    if (previous?.state === "sending" && now - previous.at < DELIVERY_INFLIGHT_MS) return json({ retry: true });
    if (message.expires <= now) return json({ permanent: true });
    if (message.badgeCount !== undefined) {
      const incoming = message;
      // Strict cross-hibernation badge monotonicity invariant (W3-3):
      // - When `(scope, lease)` matches and `latest.badgeRevision >= incoming.badgeRevision`,
      //   skip `tx.put("badge", ...)` (0 SQLite writes) and normalize `message`
      //   to `latest` so reordered older retries cannot overwrite a newer badge.
      // - Whenever `badgeRevision` strictly advances (or `badge` is absent /
      //   bound to a prior scope or lease), persist `next` even if `badgeCount`
      //   matches `latest.badgeCount`: otherwise a delayed intermediate revision
      //   (e.g., rev 3 count=1 arriving after rev 4 count=0 and a DO hibernation)
      //   would see the stale stored rev 2 and overwrite count=0 with count=1.
      const snapshot = await this.ctx.storage.transaction(async tx => {
        const registration = await tx.get<Registration>("registration");
        if (!registration?.active || registration.lease !== current.lease || registration.scope !== current.scope) return null;
        const latest = await tx.get<BadgeSnapshot & { scope: string; lease: string }>("badge");
        if (latest?.scope === current.scope && latest.lease === current.lease &&
            latest.badgeRevision >= incoming.badgeRevision!) {
          return { badgeCount: latest.badgeCount, badgeRevision: latest.badgeRevision };
        }
        const next = { badgeCount: incoming.badgeCount!, badgeRevision: incoming.badgeRevision! };
        await tx.put("badge", { ...next, scope: current.scope, lease: current.lease });
        return next;
      });
      if (!snapshot) return json({ permanent: true });
      message = { ...message, ...snapshot };
    }
    this.setDelivery(message.id, "sending", Date.now());
    // The actual Apple connection runs in a normal Worker entrypoint through
    // a same-script service binding, not in Durable Object execution context.
    const response = await this.env.APNS_SENDER?.fetch(new Request("https://apns.internal/send", {
      method: "POST", body: JSON.stringify({
        token: current.token, environment: current.environment, message
      })
    })).catch(() => undefined);
    const result = response && await response.json().catch(() => ({ result: "retry" })) as { result?: string } | undefined;
    const outcome = result?.result === "sent" || result?.result === "invalid"
      ? result.result : "retry";
    this.setDelivery(message.id, outcome, Date.now());
    if (outcome === "invalid") {
      // A re-registration may have happened while APNs was responding.
      const latest = await this.ctx.storage.get<Registration>("registration");
      if (latest?.lease === current.lease) await this.ctx.storage.put("registration", { ...latest, token: "", active: false });
    }
    return json(outcome === "sent" ? { sent: true } : outcome === "invalid" ? { permanent: true } : { retry: true });
  }
}
