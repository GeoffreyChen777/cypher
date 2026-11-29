/**
 * The canary check's storage dump (docs/design/e2e-chats.md §14.3): every
 * Durable Object's SQLite tables and KV pairs and every R2 object of a local
 * Edge, so a scripted session can prove that nothing it typed reaches the
 * Edge in plaintext. TEST ONLY: production (`src/index.ts`, wrangler.jsonc)
 * never imports this; it runs inside the workerd tests and inside the canary
 * Worker (canary-worker.ts) under `wrangler dev`.
 */

/** Internal DO path of the dump; never forwarded by the production Worker. */
export const CANARY_DUMP_PATH = "/__canary/dump";
/** R2 prefix where canary DOs record themselves (excluded from the dump). */
export const CANARY_INDEX_PREFIX = "__canary/do/";

/** A SQL or KV value: text and numbers as they are, bytes as base64. */
export type DumpValue = string | number | null | { b64: string };

export interface DoDump {
  className: string;
  id: string;
  tables: Record<string, Record<string, DumpValue>[]>;
  /** The KV API's pairs, JSON with bytes as `{ b64 }`. */
  kv: Record<string, unknown>;
}

export interface R2Dump {
  key: string;
  size: number;
  b64: string;
}

export interface CanaryDump {
  at: number;
  durableObjects: DoDump[];
  r2: R2Dump[];
}

export const toBase64 = (bytes: Uint8Array): string => {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
};

const dumpValue = (value: unknown): DumpValue => {
  if (value === null || value === undefined) return null;
  if (typeof value === "string" || typeof value === "number") return value;
  if (value instanceof ArrayBuffer) return { b64: toBase64(new Uint8Array(value)) };
  if (ArrayBuffer.isView(value)) return { b64: toBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)) };
  return String(value);
};

const kvValue = (value: unknown): unknown =>
  JSON.parse(JSON.stringify(value, (_key, inner: unknown) => {
    if (inner instanceof ArrayBuffer) return { b64: toBase64(new Uint8Array(inner)) };
    if (ArrayBuffer.isView(inner)) return { b64: toBase64(new Uint8Array(inner.buffer, inner.byteOffset, inner.byteLength)) };
    return inner;
  }) ?? "null");

/** Everything one DO stores: every user table (the runtime's own `_cf_*`
 * tables are not readable) and every KV pair. */
export const dumpStorage = async (ctx: DurableObjectState, className: string): Promise<DoDump> => {
  const sql = ctx.storage.sql;
  const tables: DoDump["tables"] = {};
  const names = [...sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")]
    .map((raw) => raw.name as string)
    .filter((name) => !name.startsWith("_cf_") && !name.startsWith("sqlite_"));
  for (const name of names) {
    tables[name] = [...sql.exec(`SELECT * FROM "${name.replace(/"/g, "\"\"")}"`)].map((raw) =>
      Object.fromEntries(Object.entries(raw).map(([column, value]) => [column, dumpValue(value)]))
    );
  }
  const kv: Record<string, unknown> = {};
  for (const [key, value] of await ctx.storage.list()) kv[key] = kvValue(value);
  return { className, id: ctx.id.toString(), tables, kv };
};

/** Every R2 object but the canary index, with its bytes. */
export const dumpR2 = async (bucket: R2Bucket): Promise<R2Dump[]> => {
  const out: R2Dump[] = [];
  let cursor: string | undefined;
  do {
    const page = await bucket.list({ limit: 1000, ...(cursor ? { cursor } : {}) });
    for (const object of page.objects) {
      if (object.key.startsWith(CANARY_INDEX_PREFIX)) continue;
      const body = await bucket.get(object.key);
      const bytes = body ? new Uint8Array(await body.arrayBuffer()) : new Uint8Array();
      out.push({ key: object.key, size: object.size, b64: toBase64(bytes) });
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor !== undefined);
  return out;
};
