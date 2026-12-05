/**
 * End-to-end encryption, the Edge's part (docs/design/e2e-chats.md §3.9,
 * §4.2, §5.1): the envelope header check an `e2e1` room runs on every write
 * (no cryptography, no key), and the TrustRoom's validation of the key,
 * envelope, recovery and policy records it stores (shape, sizes, the
 * signature of a member as the chain stood). The Rust (crates/e2e) and
 * Swift (apps/ios/Cypher/Sync/E2E*.swift) implementations run the same
 * vectors, protocol/vectors/e2e-rows-v1.json and e2e-keys-v1.json
 * (protocol/README.md).
 *
 * Devices verify everything themselves; this only keeps a stolen bearer
 * from filling the tables with junk.
 */

import { applyEntry, emptyState, parseEntry, type ChainState, type DevicePublic } from "../trust/trust-chain";

// ── envelopes (§4.2) ──────────────────────────────────────────────────────

export const MAGIC = Uint8Array.of(0x43, 0x59, 0x45, 0x31); // "CYE1"
export const HEADER_LEN = 28;
export const OVERHEAD = 44;
export const ROOM = "e2e1";
export const FIELD_PREFIX = "e2e1:";

export const KIND = {
  row: 1,
  checkpoint: 2,
  frontier: 3,
  field: 4,
  blob: 5,
  attachment: 6,
  presence: 7
} as const;
export type Kind = keyof typeof KIND;

export type HeaderRefusal =
  | "not_envelope"
  | "truncated"
  | "unknown_version"
  | "unknown_kind"
  | "unknown_algorithm"
  | "unknown_flags"
  | "wrong_kind";

/**
 * Why `bytes` is not an envelope of `expected` kind, or `undefined` when its
 * header is well formed: magic, version 01, a known kind, algorithm 01
 * (ChaCha20-Poly1305), flags 00 and at least 44 bytes.
 */
export const checkHeader = (bytes: Uint8Array, expected?: Kind): HeaderRefusal | undefined => {
  if (bytes.length < 4 || MAGIC.some((b, i) => bytes[i] !== b)) return "not_envelope";
  if (bytes.length < HEADER_LEN) return "truncated";
  if (bytes[4] !== 1) return "unknown_version";
  const kind = bytes[5]!;
  if (kind < 1 || kind > 7) return "unknown_kind";
  if (bytes[6] !== 1) return "unknown_algorithm";
  if (bytes[7] !== 0) return "unknown_flags";
  if (bytes.length < OVERHEAD) return "truncated";
  if (expected !== undefined && kind !== KIND[expected]) return "wrong_kind";
  return undefined;
};

// ── records (§3.2, §3.3, §3.7, §3.10) ─────────────────────────────────────

export interface AkRecord {
  v: 1;
  version: number;
  commit: string;
  chainSeq: number;
  prev?: string;
  by: string;
  at: number;
  sig: string;
}

export interface KeyEnvelope {
  v: 1;
  version: number;
  to: string;
  toKey: string;
  enc: string;
  ct: string;
  by: string;
  at: number;
  sig: string;
}

export interface KdfParams {
  alg: "argon2id";
  m: number;
  t: number;
  p: number;
  salt: string;
}

export interface RecoveryRecord {
  v: 1;
  rev: number;
  kdf: KdfParams;
  pub: string;
  by: string;
  at: number;
  sig: string;
}

export interface PolicyRecord {
  v: 1;
  rev: number;
  newChats: "encrypted" | "plain";
  since: number;
  by: string;
  at: number;
  sig: string;
}

export const RECOVERY = "recovery";
const MAX_FIELD = 128;
const HEX = (bytes: number) => new RegExp(`^[0-9a-f]{${bytes * 2}}$`);
const HEX16 = HEX(16);
const HEX32 = HEX(32);
const HEX64 = HEX(64);
const B64URL = /^[A-Za-z0-9_-]*$/;
const encoder = new TextEncoder();

const isU32 = (value: unknown): value is number =>
  typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 0xffffffff;
const isU64 = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const isId = (value: unknown): value is string =>
  typeof value === "string" && value.length > 0 && encoder.encode(value).length <= MAX_FIELD;
const isHex = (re: RegExp, value: unknown): value is string => typeof value === "string" && re.test(value);
/** Unpadded base64url of exactly `bytes` bytes. */
const isB64 = (value: unknown, bytes: number): value is string =>
  typeof value === "string" && B64URL.test(value) && value.length === Math.ceil((bytes * 4) / 3);
const object = (value: unknown): Record<string, unknown> | undefined =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : undefined;

export const parseAkRecord = (value: unknown): AkRecord | undefined => {
  const r = object(value);
  if (
    !r || r.v !== 1 || !isU32(r.version) || r.version < 1 || !isHex(HEX32, r.commit) ||
    !isU64(r.chainSeq) || r.chainSeq < 1 || !isId(r.by) || !isU64(r.at) || !isHex(HEX64, r.sig)
  ) {
    return undefined;
  }
  const hasPrev = r.prev !== undefined;
  if (hasPrev !== (r.version > 1) || (hasPrev && !isB64(r.prev, 60))) return undefined;
  return {
    v: 1,
    version: r.version,
    commit: r.commit,
    chainSeq: r.chainSeq,
    ...(hasPrev ? { prev: r.prev as string } : {}),
    by: r.by,
    at: r.at,
    sig: r.sig
  };
};

export const parseKeyEnvelope = (value: unknown): KeyEnvelope | undefined => {
  const e = object(value);
  if (
    !e || e.v !== 1 || !isU32(e.version) || e.version < 1 || !isId(e.to) || !isHex(HEX32, e.toKey) ||
    !isHex(HEX32, e.enc) || !isB64(e.ct, 48) || !isId(e.by) || !isU64(e.at) || !isHex(HEX64, e.sig)
  ) {
    return undefined;
  }
  return { v: 1, version: e.version, to: e.to, toKey: e.toKey, enc: e.enc, ct: e.ct, by: e.by, at: e.at, sig: e.sig };
};

/** The parameters a device accepts (crates/e2e/src/recovery.rs). */
const KDF_BOUNDS = { m: [19_456, 262_144], t: [1, 10], p: [1, 4] } as const;

export const parseRecoveryRecord = (value: unknown): RecoveryRecord | undefined => {
  const r = object(value);
  const k = object(r?.kdf);
  if (
    !r || !k || r.v !== 1 || !isU32(r.rev) || k.alg !== "argon2id" ||
    !isU32(k.m) || k.m < KDF_BOUNDS.m[0] || k.m > KDF_BOUNDS.m[1] ||
    !isU32(k.t) || k.t < KDF_BOUNDS.t[0] || k.t > KDF_BOUNDS.t[1] ||
    !isU32(k.p) || k.p < KDF_BOUNDS.p[0] || k.p > KDF_BOUNDS.p[1] ||
    !isHex(HEX16, k.salt) || !isHex(HEX32, r.pub) || !isId(r.by) || !isU64(r.at) || !isHex(HEX64, r.sig)
  ) {
    return undefined;
  }
  return {
    v: 1,
    rev: r.rev,
    kdf: { alg: "argon2id", m: k.m, t: k.t, p: k.p, salt: k.salt },
    pub: r.pub,
    by: r.by,
    at: r.at,
    sig: r.sig
  };
};

export const parsePolicyRecord = (value: unknown): PolicyRecord | undefined => {
  const r = object(value);
  if (
    !r || r.v !== 1 || !isU32(r.rev) || (r.newChats !== "encrypted" && r.newChats !== "plain") ||
    !isU64(r.since) || !isId(r.by) || !isU64(r.at) || !isHex(HEX64, r.sig)
  ) {
    return undefined;
  }
  return { v: 1, rev: r.rev, newChats: r.newChats, since: r.since, by: r.by, at: r.at, sig: r.sig };
};

// ── signing bytes ─────────────────────────────────────────────────────────

const fromHex = (hex: string): Uint8Array => {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
};

const fromB64 = (text: string): Uint8Array => {
  const binary = atob(text.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (text.length % 4)) % 4));
  return Uint8Array.from(binary, (c) => c.charCodeAt(0));
};

class Writer {
  private parts: Uint8Array[] = [];
  bytes(value: Uint8Array): this {
    this.parts.push(value);
    return this;
  }
  u32(value: number): this {
    const out = new Uint8Array(4);
    new DataView(out.buffer).setUint32(0, value);
    return this.bytes(out);
  }
  u64(value: number): this {
    const out = new Uint8Array(8);
    new DataView(out.buffer).setBigUint64(0, BigInt(value));
    return this.bytes(out);
  }
  /** `lp(bytes)`. */
  lp(value: Uint8Array): this {
    return this.u32(value.length).bytes(value);
  }
  str(value: string): this {
    return this.lp(encoder.encode(value));
  }
  done(): Uint8Array {
    const total = this.parts.reduce((n, p) => n + p.length, 0);
    const out = new Uint8Array(total);
    let offset = 0;
    for (const part of this.parts) {
      out.set(part, offset);
      offset += part.length;
    }
    return out;
  }
}

const domain = (name: string) => encoder.encode(`cypher-e2e-${name}-v1\0`);

export const akRecordSigningBytes = (r: AkRecord): Uint8Array =>
  new Writer()
    .bytes(domain("key"))
    .u32(r.version)
    .bytes(fromHex(r.commit))
    .u64(r.chainSeq)
    .lp(r.prev === undefined ? new Uint8Array() : fromB64(r.prev))
    .str(r.by)
    .u64(r.at)
    .done();

export const envelopeSigningBytes = (e: KeyEnvelope): Uint8Array =>
  new Writer()
    .bytes(domain("env"))
    .u32(e.version)
    .str(e.to)
    .bytes(fromHex(e.toKey))
    .bytes(fromHex(e.enc))
    .bytes(fromB64(e.ct))
    .str(e.by)
    .u64(e.at)
    .done();

export const recoverySigningBytes = (r: RecoveryRecord): Uint8Array =>
  new Writer()
    .bytes(domain("rec"))
    .u32(r.rev)
    .str(r.kdf.alg)
    .u32(r.kdf.m)
    .u32(r.kdf.t)
    .u32(r.kdf.p)
    .bytes(fromHex(r.kdf.salt))
    .bytes(fromHex(r.pub))
    .str(r.by)
    .u64(r.at)
    .done();

export const policySigningBytes = (r: PolicyRecord): Uint8Array =>
  new Writer()
    .bytes(domain("pol"))
    .u32(r.rev)
    .str(r.newChats)
    .u64(r.since)
    .str(r.by)
    .u64(r.at)
    .done();

// ── verification against the chain ────────────────────────────────────────

/** Who was a member after each prefix of the chain, and with which role. */
export interface ChainPositions {
  /** `positions[l]`: members after the first `l` entries. */
  positions: Map<string, { device: DevicePublic; receiveOnly: boolean }>[];
}

/** Replay stored (already verified) entries position by position. */
export const chainPositions = async (entries: readonly unknown[]): Promise<ChainPositions | string> => {
  const state: ChainState = emptyState();
  const positions: ChainPositions["positions"] = [new Map()];
  for (const value of entries) {
    const entry = parseEntry(value);
    if (!entry) return "malformed entry";
    const refused = await applyEntry(state, entry, { signatures: false });
    if (refused) return refused;
    positions.push(
      new Map(
        [...state.members].map(([id, device]) => [id, { device, receiveOnly: state.receiveOnly.has(id) }])
      )
    );
  }
  return { positions };
};

export type RecordRefusal = "chain_behind" | "signer_not_member" | "signer_receive_only" | "bad_signature" | "malformed";

const verifyEd25519 = async (signPub: string, sig: string, bytes: Uint8Array): Promise<boolean> => {
  try {
    const key = await crypto.subtle.importKey("raw", fromHex(signPub), { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, fromHex(sig), bytes);
  } catch {
    return false;
  }
};

/** A signature by `by` as a full-control member at some position in `from..=len`. */
const verifySigner = async (
  chain: ChainPositions,
  from: number,
  to: number,
  by: string,
  sig: string,
  bytes: Uint8Array
): Promise<RecordRefusal | undefined> => {
  const len = chain.positions.length - 1;
  if (from > len) return "chain_behind";
  let refusal: RecordRefusal = "signer_not_member";
  const tried = new Set<string>();
  for (let position = from; position <= Math.min(to, len); position++) {
    const member = chain.positions[position]!.get(by);
    if (!member) continue;
    if (member.receiveOnly) {
      if (refusal === "signer_not_member") refusal = "signer_receive_only";
      continue;
    }
    if (tried.has(member.device.signPub)) continue;
    tried.add(member.device.signPub);
    if (await verifyEd25519(member.device.signPub, sig, bytes)) return undefined;
    refusal = "bad_signature";
  }
  return refusal;
};

/** Minted by a full-control member at exactly the chain position it names. */
export const verifyAkRecord = (chain: ChainPositions, r: AkRecord): Promise<RecordRefusal | undefined> =>
  verifySigner(chain, r.chainSeq, r.chainSeq, r.by, r.sig, akRecordSigningBytes(r));

/** Written by a full-control member at or after its version's chain position. */
export const verifyEnvelope = async (
  chain: ChainPositions,
  record: AkRecord,
  e: KeyEnvelope
): Promise<RecordRefusal | undefined> => {
  if (e.version !== record.version) return "malformed";
  return verifySigner(chain, record.chainSeq, Infinity, e.by, e.sig, envelopeSigningBytes(e));
};

/** Signed by `by` as a full-control member of the chain as it stands now:
 * what the TrustRoom requires of every record it accepts (a removed or
 * receive-only device writes nothing new). */
export const verifyCurrentSigner = (
  chain: ChainPositions,
  by: string,
  sig: string,
  bytes: Uint8Array
): Promise<RecordRefusal | undefined> => {
  const len = chain.positions.length - 1;
  return verifySigner(chain, len, len, by, sig, bytes);
};

/** Recovery and policy records: signed by a current full-control member. */
export const verifyRecovery = (chain: ChainPositions, r: RecoveryRecord): Promise<RecordRefusal | undefined> => {
  const len = chain.positions.length - 1;
  return verifySigner(chain, len, len, r.by, r.sig, recoverySigningBytes(r));
};

export const verifyPolicy = (chain: ChainPositions, r: PolicyRecord): Promise<RecordRefusal | undefined> => {
  const len = chain.positions.length - 1;
  return verifySigner(chain, len, len, r.by, r.sig, policySigningBytes(r));
};
