/**
 * The TrustRoom's end-to-end key records (docs/design/e2e-chats.md §3.9):
 * account-key (AK) records, the HPKE envelopes that carry each AK version to
 * a device or to the recovery key, the recovery record and the policy
 * record. All of them are signed by a member device; none of them opens
 * anything for the Edge.
 *
 *   GET  /e2e                                   → { head, keys, envelopes, recovery, policy, newChats }
 *   POST /e2e/keys      { expect, key, envelopes } → { head }; 409 { error: "conflict", head }
 *   PUT  /e2e/envelopes { envelopes }              → { ok, inserted, head }
 *   PUT  /e2e/recovery  { expectRev, recovery, envelopes } → { rev, head }; 409 on a stale `expectRev`
 *   PUT  /e2e/policy    { expectRev, policy }      → { rev, head }; 409 on a stale `expectRev`
 *
 * Every write is validated against the stored chain (e2e/e2e-records.ts):
 * shape and sizes, and the signature of a **current** full-control member
 * (the Edge accepts nothing new from a removed or receive-only device; an
 * AK record must in addition be valid at the chain position it names). An
 * envelope's recipient is a current member under the X25519 key the chain
 * lists for it, or `recovery` under the current recovery record's public
 * key. Versions and revisions move by compare-and-swap, one write at a time
 * (`blockConcurrencyWhile`). Envelopes are insert-or-ignore: a stored one is
 * never replaced. Devices verify everything again themselves.
 *
 * `head` (`E2eHead`) is what tells a device to fetch again: the newest AK
 * version, the recovery and policy revisions, and `rev`, a counter bumped by
 * every accepted change (envelopes included).
 */
import {
  chainPositions,
  parseAkRecord,
  parseKeyEnvelope,
  parsePolicyRecord,
  parseRecoveryRecord,
  RECOVERY,
  verifyAkRecord,
  verifyCurrentSigner,
  verifyPolicy,
  verifyRecovery,
  envelopeSigningBytes,
  akRecordSigningBytes,
  type AkRecord,
  type ChainPositions,
  type KeyEnvelope,
  type RecoveryRecord
} from "../e2e/e2e-records";
import { json } from "../env";

/** The account's E2E state as a device tracks it. */
export interface E2eHead {
  /** Newest AK version, 0 = none. */
  keys: number;
  /** Recovery record revision, 0 = none. */
  recoveryRev: number;
  /** Policy record revision, 0 = none. */
  policyRev: number;
  /** Bumped by every accepted change. */
  rev: number;
}

/** The Worker var `E2E_NEW_CHATS` (§8.1): what clients offer. */
export type NewChatsSwitch = "off" | "manual" | "auto";
export const newChatsSwitch = (raw: string | undefined): NewChatsSwitch =>
  raw === "manual" || raw === "auto" ? raw : "off";

/** e2e routes carry a key record plus one envelope per member. */
export const E2E_MAX_BODY = 64 * 1024;
export const MAX_ENVELOPES_PER_WRITE = 64;
const MAX_VERSIONS = 4096;
const MAX_ENVELOPES = 16_384;

type Invalid = { error: "invalid"; reason: string; index?: number };
const invalid = (reason: string, index?: number): Response =>
  json({ error: "invalid", reason, ...(index === undefined ? {} : { index }) } satisfies Invalid, 400);

export class TrustE2e {
  private positions?: ChainPositions;

  constructor(
    private readonly ctx: DurableObjectState,
    private readonly entries: () => unknown[],
    /** Called after every accepted change (the head push to registries). */
    private readonly changed: () => void
  ) {
    const sql = ctx.storage.sql;
    sql.exec("CREATE TABLE IF NOT EXISTS e2e_keys (version INTEGER PRIMARY KEY, body TEXT NOT NULL)");
    sql.exec(
      "CREATE TABLE IF NOT EXISTS e2e_envelopes (version INTEGER NOT NULL, recipient TEXT NOT NULL, to_key TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (version, recipient, to_key))"
    );
    sql.exec("CREATE TABLE IF NOT EXISTS e2e_recovery (id INTEGER PRIMARY KEY CHECK (id = 1), rev INTEGER NOT NULL, body TEXT NOT NULL)");
    sql.exec("CREATE TABLE IF NOT EXISTS e2e_policy (id INTEGER PRIMARY KEY CHECK (id = 1), rev INTEGER NOT NULL, body TEXT NOT NULL)");
    sql.exec("CREATE TABLE IF NOT EXISTS e2e_kv (key TEXT PRIMARY KEY, value INTEGER NOT NULL)");
  }

  /** The chain grew: positions are replayed again on the next write. */
  chainChanged(): void {
    this.positions = undefined;
  }

  head(): E2eHead {
    const sql = this.ctx.storage.sql;
    const one = (query: string): number => Number([...sql.exec(query)][0]?.n ?? 0);
    return {
      keys: one("SELECT COALESCE(MAX(version), 0) AS n FROM e2e_keys"),
      recoveryRev: one("SELECT COALESCE(MAX(rev), 0) AS n FROM e2e_recovery"),
      policyRev: one("SELECT COALESCE(MAX(rev), 0) AS n FROM e2e_policy"),
      rev: one("SELECT COALESCE(MAX(value), 0) AS n FROM e2e_kv WHERE key = 'rev'")
    };
  }

  async fetch(request: Request, rest: string[], body: () => Promise<unknown>, newChats: NewChatsSwitch): Promise<Response> {
    const route = rest.join("/");
    if (route === "" && request.method === "GET") return json(this.snapshot(newChats));
    const writes: Record<string, [string, (value: Record<string, unknown>) => Promise<Response>]> = {
      keys: ["POST", (value) => this.putKey(value)],
      envelopes: ["PUT", (value) => this.putEnvelopes(value)],
      recovery: ["PUT", (value) => this.putRecovery(value)],
      policy: ["PUT", (value) => this.putPolicy(value)]
    };
    const write = writes[route];
    if (!write) return json({ error: "not_found" }, 404);
    if (request.method !== write[0]) return json({ error: "method not allowed" }, 405);
    const value = await body();
    if (value === undefined) return json({ error: "too_large" }, 413);
    if (typeof value !== "object" || value === null || Array.isArray(value)) return invalid("malformed body");
    // One write at a time: validation awaits WebCrypto, and two writes of
    // the same version or revision must not both pass.
    return this.ctx.blockConcurrencyWhile(() => write[1](value as Record<string, unknown>));
  }

  private snapshot(newChats: NewChatsSwitch) {
    const sql = this.ctx.storage.sql;
    const bodies = (query: string) => [...sql.exec(query)].map((raw) => JSON.parse(raw.body as string) as unknown);
    return {
      head: this.head(),
      keys: bodies("SELECT body FROM e2e_keys ORDER BY version"),
      envelopes: bodies("SELECT body FROM e2e_envelopes ORDER BY version, recipient, to_key"),
      recovery: bodies("SELECT body FROM e2e_recovery")[0] ?? null,
      policy: bodies("SELECT body FROM e2e_policy")[0] ?? null,
      newChats
    };
  }

  private async chain(): Promise<ChainPositions> {
    if (!this.positions) {
      const positions = await chainPositions(this.entries());
      if (typeof positions === "string") throw new Error(`stored trust chain is corrupt: ${positions}`);
      this.positions = positions;
    }
    return this.positions;
  }

  private record(version: number): AkRecord | undefined {
    const raw = [...this.ctx.storage.sql.exec("SELECT body FROM e2e_keys WHERE version = ?", version)][0];
    return raw ? parseAkRecord(JSON.parse(raw.body as string)) : undefined;
  }

  private recovery(): RecoveryRecord | undefined {
    const raw = [...this.ctx.storage.sql.exec("SELECT body FROM e2e_recovery")][0];
    return raw ? parseRecoveryRecord(JSON.parse(raw.body as string)) : undefined;
  }

  private count(table: string): number {
    return Number([...this.ctx.storage.sql.exec(`SELECT COUNT(*) AS n FROM ${table}`)][0]?.n ?? 0);
  }

  private bump(): void {
    this.ctx.storage.sql.exec(
      "INSERT INTO e2e_kv (key, value) VALUES ('rev', 1) ON CONFLICT(key) DO UPDATE SET value = value + 1"
    );
    this.changed();
  }

  /**
   * Parse and check a list of envelopes: shape, a stored (or `pending`) AK
   * version, a recipient the chain or the recovery record names under that
   * key, and a current full-control writer. `recoveryPub` is the recovery
   * public key the `recovery` recipient must be sealed to (undefined = none
   * may be). Answers the envelopes or the refusal.
   */
  private async envelopes(
    raw: unknown,
    options: { pending?: AkRecord; recoveryPub?: string; onlyRecovery?: boolean }
  ): Promise<KeyEnvelope[] | Response> {
    if (raw === undefined) return [];
    if (!Array.isArray(raw)) return invalid("envelopes must be a list");
    if (raw.length > MAX_ENVELOPES_PER_WRITE) return invalid("too many envelopes");
    const chain = await this.chain();
    const current = chain.positions[chain.positions.length - 1]!;
    const out: KeyEnvelope[] = [];
    for (const [index, value] of raw.entries()) {
      const envelope = parseKeyEnvelope(value);
      if (!envelope) return invalid("malformed envelope", index);
      const record = options.pending?.version === envelope.version ? options.pending : this.record(envelope.version);
      if (!record) return invalid("unknown_version", index);
      if (options.pending && envelope.version !== options.pending.version) return invalid("wrong_version", index);
      if (envelope.to === RECOVERY) {
        if (options.recoveryPub === undefined) return invalid("no_recovery_record", index);
        if (envelope.toKey !== options.recoveryPub) return invalid("wrong_recovery_key", index);
      } else {
        if (options.onlyRecovery) return invalid("not_recovery", index);
        const member = current.get(envelope.to);
        if (!member) return invalid("recipient_not_member", index);
        if (member.device.dhPub !== envelope.toKey) return invalid("wrong_recipient_key", index);
      }
      const refused = await verifyCurrentSigner(chain, envelope.by, envelope.sig, envelopeSigningBytes(envelope));
      if (refused) return invalid(refused, index);
      out.push(envelope);
    }
    if (this.count("e2e_envelopes") + out.length > MAX_ENVELOPES) return json({ error: "full" }, 409);
    return out;
  }

  /** Insert-or-ignore; answers how many were new. */
  private insertEnvelopes(envelopes: KeyEnvelope[]): number {
    // `rowsWritten` also counts index rows, so count the table instead.
    const before = this.count("e2e_envelopes");
    for (const envelope of envelopes) {
      this.ctx.storage.sql.exec(
        "INSERT OR IGNORE INTO e2e_envelopes (version, recipient, to_key, body) VALUES (?, ?, ?, ?)",
        envelope.version, envelope.to, envelope.toKey, JSON.stringify(envelope)
      );
    }
    return this.count("e2e_envelopes") - before;
  }

  private async putKey(body: Record<string, unknown>): Promise<Response> {
    const head = this.head();
    if (body.expect !== head.keys) return json({ error: "conflict", head }, 409);
    const key = parseAkRecord(body.key);
    if (!key) return invalid("malformed key record");
    if (key.version !== head.keys + 1) return invalid("version");
    if (key.version > MAX_VERSIONS) return json({ error: "full" }, 409);
    const previous = head.keys > 0 ? this.record(head.keys) : undefined;
    if (previous && key.chainSeq < previous.chainSeq) return invalid("chain_regression");
    const chain = await this.chain();
    const refused =
      (await verifyAkRecord(chain, key)) ??
      (await verifyCurrentSigner(chain, key.by, key.sig, akRecordSigningBytes(key)));
    if (refused) return invalid(refused);
    const envelopes = await this.envelopes(body.envelopes, { pending: key, recoveryPub: this.recovery()?.pub });
    if (envelopes instanceof Response) return envelopes;
    this.ctx.storage.sql.exec("INSERT INTO e2e_keys (version, body) VALUES (?, ?)", key.version, JSON.stringify(key));
    this.insertEnvelopes(envelopes);
    this.bump();
    return json({ head: this.head() });
  }

  private async putEnvelopes(body: Record<string, unknown>): Promise<Response> {
    if (!Array.isArray(body.envelopes)) return invalid("envelopes must be a list");
    const envelopes = await this.envelopes(body.envelopes, { recoveryPub: this.recovery()?.pub });
    if (envelopes instanceof Response) return envelopes;
    const inserted = this.insertEnvelopes(envelopes);
    if (inserted > 0) this.bump();
    return json({ ok: true, inserted, head: this.head() });
  }

  private async putRecovery(body: Record<string, unknown>): Promise<Response> {
    const head = this.head();
    if (body.expectRev !== head.recoveryRev) return json({ error: "conflict", head }, 409);
    const recovery = parseRecoveryRecord(body.recovery);
    if (!recovery) return invalid("malformed recovery record");
    if (recovery.rev !== head.recoveryRev + 1) return invalid("rev");
    const refused = await verifyRecovery(await this.chain(), recovery);
    if (refused) return invalid(refused);
    const envelopes = await this.envelopes(body.envelopes, { recoveryPub: recovery.pub, onlyRecovery: true });
    if (envelopes instanceof Response) return envelopes;
    // A passphrase must open the newest key: its envelope comes with the
    // record or is already stored (a re-signed record keeps its key).
    if (head.keys > 0) {
      const sealed = envelopes.some((e) => e.version === head.keys) ||
        [...this.ctx.storage.sql.exec(
          "SELECT 1 FROM e2e_envelopes WHERE version = ? AND recipient = ? AND to_key = ?",
          head.keys, RECOVERY, recovery.pub
        )].length > 0;
      if (!sealed) return invalid("recovery_envelope_missing");
    }
    const sql = this.ctx.storage.sql;
    sql.exec(
      "INSERT INTO e2e_recovery (id, rev, body) VALUES (1, ?, ?) ON CONFLICT(id) DO UPDATE SET rev = excluded.rev, body = excluded.body",
      recovery.rev, JSON.stringify(recovery)
    );
    // The old passphrase's envelopes go: only the current one opens anything.
    sql.exec("DELETE FROM e2e_envelopes WHERE recipient = ? AND to_key != ?", RECOVERY, recovery.pub);
    this.insertEnvelopes(envelopes);
    this.bump();
    return json({ rev: recovery.rev, head: this.head() });
  }

  private async putPolicy(body: Record<string, unknown>): Promise<Response> {
    const head = this.head();
    if (body.expectRev !== head.policyRev) return json({ error: "conflict", head }, 409);
    const policy = parsePolicyRecord(body.policy);
    if (!policy) return invalid("malformed policy record");
    if (policy.rev !== head.policyRev + 1) return invalid("rev");
    const refused = await verifyPolicy(await this.chain(), policy);
    if (refused) return invalid(refused);
    this.ctx.storage.sql.exec(
      "INSERT INTO e2e_policy (id, rev, body) VALUES (1, ?, ?) ON CONFLICT(id) DO UPDATE SET rev = excluded.rev, body = excluded.body",
      policy.rev, JSON.stringify(policy)
    );
    this.bump();
    return json({ rev: policy.rev, head: this.head() });
  }
}
