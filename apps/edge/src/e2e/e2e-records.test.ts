import { describe, expect, it } from "vitest";
import keys from "../../../../protocol/vectors/e2e-keys-v1.json";
import rows from "../../../../protocol/vectors/e2e-rows-v1.json";
import { toHex } from "../trust/trust-chain";
import {
  akRecordSigningBytes,
  chainPositions,
  checkHeader,
  envelopeSigningBytes,
  type Kind,
  parseAkRecord,
  parseKeyEnvelope,
  parsePolicyRecord,
  parseRecoveryRecord,
  policySigningBytes,
  recoverySigningBytes,
  verifyAkRecord,
  verifyEnvelope,
  verifyPolicy,
  verifyRecovery,
  type ChainPositions
} from "./e2e-records";

// The shared vectors, which the Rust and Swift implementations run too
// (protocol/README.md).

const fromHex = (hex: string): Uint8Array => {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
};

describe("e2e envelope header", () => {
  for (const c of rows.seal) {
    it(`accepts the ${c.name} envelope`, () => {
      expect(checkHeader(fromHex(c.envelope), c.binding.kind as Kind)).toBeUndefined();
    });
  }
  for (const c of rows.open) {
    it(`header check: ${c.name}`, () => {
      expect(checkHeader(fromHex(c.envelope), c.binding.kind as Kind) ?? null).toBe(c.headerReason);
    });
  }
  it("checks only the structure without an expected kind", () => {
    const field = rows.seal.find((c) => c.binding.kind === "field")!;
    expect(checkHeader(fromHex(field.envelope))).toBeUndefined();
  });
});

describe("e2e key records", () => {
  const load = async (): Promise<ChainPositions> => {
    const chain = await chainPositions(keys.chain.entries);
    if (typeof chain === "string") throw new Error(chain);
    return chain;
  };

  it("encodes the signing bytes of every record like Rust", () => {
    for (const c of keys.records) {
      expect(toHex(akRecordSigningBytes(parseAkRecord(c.record)!))).toBe(c.signingBytes);
    }
    for (const c of keys.envelopes) {
      expect(toHex(envelopeSigningBytes(parseKeyEnvelope(c.envelope)!))).toBe(c.signingBytes);
    }
    expect(toHex(recoverySigningBytes(parseRecoveryRecord(keys.recovery.record.record)!))).toBe(
      keys.recovery.record.signingBytes
    );
    for (const c of keys.policy.records) {
      expect(toHex(policySigningBytes(parsePolicyRecord(c.record)!))).toBe(c.signingBytes);
    }
  });

  it("verifies the published records against the chain", async () => {
    const chain = await load();
    const records = keys.records.map((c) => parseAkRecord(c.record)!);
    for (const record of records) expect(await verifyAkRecord(chain, record)).toBeUndefined();
    for (const c of keys.envelopes) {
      const envelope = parseKeyEnvelope(c.envelope)!;
      const record = records.find((r) => r.version === envelope.version)!;
      expect(await verifyEnvelope(chain, record, envelope)).toBeUndefined();
    }
    expect(await verifyRecovery(chain, parseRecoveryRecord(keys.recovery.record.record)!)).toBeUndefined();
    for (const c of keys.policy.records) {
      expect(await verifyPolicy(chain, parsePolicyRecord(c.record)!)).toBeUndefined();
    }
  });

  for (const c of keys.refusals) {
    if (!["record", "envelope", "recovery", "policy"].includes(c.check)) continue;
    it(`refuses ${c.name}`, async () => {
      const chain = await load();
      const records = keys.records.map((r) => parseAkRecord(r.record)!);
      let reason: string | undefined;
      if (c.check === "record") {
        const record = parseAkRecord(c.item);
        reason = record ? await verifyAkRecord(chain, record) : "unsupported_format";
      } else if (c.check === "envelope") {
        const envelope = parseKeyEnvelope(c.item)!;
        reason = await verifyEnvelope(chain, records.find((r) => r.version === envelope.version)!, envelope);
      } else if (c.check === "recovery") {
        reason = await verifyRecovery(chain, parseRecoveryRecord(c.item)!);
      } else {
        reason = await verifyPolicy(chain, parsePolicyRecord(c.item)!);
      }
      expect(reason).toBe(c.reason);
    });
  }

  it("refuses malformed shapes", () => {
    const record = keys.records[1]!.record;
    expect(parseAkRecord({ ...record, prev: undefined })).toBeUndefined();
    expect(parseAkRecord({ ...keys.records[0]!.record, prev: record.prev })).toBeUndefined();
    expect(parseAkRecord({ ...record, commit: record.commit.toUpperCase() })).toBeUndefined();
    expect(parseAkRecord({ ...record, chainSeq: 0 })).toBeUndefined();
    const envelope = keys.envelopes[0]!.envelope;
    expect(parseKeyEnvelope({ ...envelope, ct: envelope.ct + "A" })).toBeUndefined();
    expect(parseKeyEnvelope({ ...envelope, to: "x".repeat(129) })).toBeUndefined();
    const recovery = keys.recovery.record.record;
    expect(parseRecoveryRecord({ ...recovery, kdf: { ...recovery.kdf, m: 4 * 1024 * 1024 } })).toBeUndefined();
    expect(parseRecoveryRecord({ ...recovery, kdf: { ...recovery.kdf, alg: "scrypt" } })).toBeUndefined();
    expect(parsePolicyRecord({ ...keys.policy.records[0]!.record, newChats: "maybe" })).toBeUndefined();
  });
});
