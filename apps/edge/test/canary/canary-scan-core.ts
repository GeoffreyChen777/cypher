/**
 * Search a canary dump (canary-dump.ts) for canary strings
 * (docs/design/e2e-chats.md §14.3). TEST ONLY. Pure: the Node script
 * scripts/canary-scan.mjs adds a Loro decoder, the workerd tests run it
 * without one.
 *
 * Every byte string on the Edge is searched as it is stored, and again after
 * the decodings that could hide plaintext from a byte search: base64 (R2
 * backups and frames carry rows and checkpoints as base64), a ChatRoom's
 * chunked blobs put back together, and, through `docs`, a room's checkpoint
 * and rows imported into one Loro doc (whose snapshots may compress text).
 */
import type { CanaryDump, DumpValue } from "./canary-dump";

export interface Hit {
  needle: string;
  /** `ChatRoom/<id>/rows[3].bytes`, `r2:<key>`, … */
  where: string;
  /** `raw`, `base64`, `docs`. */
  how: string;
}

/** Decodes the byte strings of one room (checkpoint first, then rows) into
 * text, or `undefined` when they aren't a doc. */
export type DocDecoder = (parts: Uint8Array[]) => string | undefined;

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const BASE64 = /^[A-Za-z0-9+/_-]{8,}={0,2}$/;

const fromBase64 = (text: string): Uint8Array | undefined => {
  try {
    const normal = text.replace(/-/g, "+").replace(/_/g, "/");
    const binary = atob(normal + "=".repeat((4 - (normal.length % 4)) % 4));
    return Uint8Array.from(binary, (c) => c.charCodeAt(0));
  } catch {
    return undefined;
  }
};

const contains = (haystack: Uint8Array, needle: Uint8Array): boolean => {
  if (needle.length === 0 || needle.length > haystack.length) return false;
  outer: for (let i = 0; i <= haystack.length - needle.length; i++) {
    for (let j = 0; j < needle.length; j++) if (haystack[i + j] !== needle[j]) continue outer;
    return true;
  }
  return false;
};

const valueBytes = (value: DumpValue): Uint8Array | undefined => {
  if (value === null || typeof value === "number") return undefined;
  if (typeof value === "string") return encoder.encode(value);
  return fromBase64(value.b64);
};

export const scanDump = (dump: CanaryDump, needles: readonly string[], docs?: DocDecoder): Hit[] => {
  const encoded = needles.map((needle) => ({ needle, bytes: encoder.encode(needle) }));
  const hits: Hit[] = [];
  const seen = new Set<string>();
  const hit = (needle: string, where: string, how: string) => {
    const key = `${needle}\u0000${where}\u0000${how}`;
    if (!seen.has(key)) {
      seen.add(key);
      hits.push({ needle, where, how });
    }
  };
  const search = (bytes: Uint8Array, where: string, how: string) => {
    for (const { needle, bytes: wanted } of encoded) if (contains(bytes, wanted)) hit(needle, where, how);
  };
  /** Raw, then every base64-looking string inside it (as JSON, or whole). */
  const deep = (bytes: Uint8Array, where: string) => {
    search(bytes, where, "raw");
    const text = decoder.decode(bytes);
    const strings: string[] = [];
    try {
      const walk = (value: unknown) => {
        if (typeof value === "string") strings.push(value);
        else if (Array.isArray(value)) value.forEach(walk);
        else if (value && typeof value === "object") Object.values(value).forEach(walk);
      };
      walk(JSON.parse(text));
    } catch {
      strings.push(text);
    }
    for (const value of strings) {
      const candidate = value.startsWith("e2e1:") ? value.slice(5) : value;
      if (!BASE64.test(candidate)) continue;
      const decoded = fromBase64(candidate);
      if (decoded) search(decoded, where, "base64");
    }
  };

  for (const room of dump.durableObjects) {
    const base = `${room.className}/${room.id}`;
    for (const [table, rows] of Object.entries(room.tables)) {
      rows.forEach((row, index) => {
        for (const [column, value] of Object.entries(row)) {
          const bytes = valueBytes(value);
          if (bytes) deep(bytes, `${base}/${table}[${index}].${column}`);
        }
      });
    }
    for (const [key, value] of Object.entries(room.kv)) deep(encoder.encode(JSON.stringify(value)), `${base}/kv:${key}`);

    // A ChatRoom's blobs, put back together, and its doc as a whole.
    const blobs = new Map<string, Uint8Array[]>();
    for (const row of [...(room.tables.blobs ?? [])].sort((a, b) => Number(a.idx) - Number(b.idx))) {
      const bytes = valueBytes(row.bytes ?? null);
      if (typeof row.name === "string" && bytes) blobs.set(row.name, [...(blobs.get(row.name) ?? []), bytes]);
    }
    const joined = new Map([...blobs].map(([name, parts]) => [name, concat(parts)]));
    for (const [name, bytes] of joined) deep(bytes, `${base}/blob:${name}`);
    if (docs) {
      const parts = [joined.get("checkpoint"), ...(room.tables.rows ?? []).map((row) => valueBytes(row.bytes ?? null))]
        .filter((bytes): bytes is Uint8Array => bytes !== undefined);
      const text = parts.length > 0 ? docs(parts) : undefined;
      if (text !== undefined) search(encoder.encode(text), `${base}/doc`, "docs");
    }
  }

  for (const object of dump.r2) {
    const bytes = fromBase64(object.b64) ?? new Uint8Array();
    const where = `r2:${object.key}`;
    deep(bytes, where);
    if (!docs) continue;
    // A ChatRoom backup: { checkpoint, rows: [{ bytes }] } in base64.
    try {
      const backup = JSON.parse(decoder.decode(bytes)) as { checkpoint?: unknown; rows?: { bytes?: unknown }[] };
      const parts = [backup.checkpoint, ...(backup.rows ?? []).map((row) => row.bytes)]
        .map((value) => (typeof value === "string" ? fromBase64(value) : undefined))
        .filter((value): value is Uint8Array => value !== undefined);
      const text = parts.length > 0 ? docs(parts) : undefined;
      if (text !== undefined) search(encoder.encode(text), `${where}/doc`, "docs");
    } catch {
      const text = docs([bytes]);
      if (text !== undefined) search(encoder.encode(text), `${where}/doc`, "docs");
    }
  }
  return hits;
};

const concat = (parts: Uint8Array[]): Uint8Array => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
};
