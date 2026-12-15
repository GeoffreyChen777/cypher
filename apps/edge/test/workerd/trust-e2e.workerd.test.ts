/**
 * The TrustRoom's end-to-end key records (docs/design/e2e-chats.md §3.9), on
 * real Durable Object SQLite, fed the shared vectors
 * (protocol/vectors/e2e-keys-v1.json) and records signed here with the
 * vectors' device keys.
 *
 * Why it matters: the AK, its envelopes, the recovery record and the policy
 * are what every device trusts after verifying them, so the Edge must keep a
 * stolen bearer from filling them with junk, and must never let two writers
 * mint the same version or revision.
 *
 * What must stay true: versions and revisions move only by compare-and-swap
 * (the loser of a race gets 409 with the head); every record carries a valid
 * signature of a current full-control member (an AK record also at the
 * chain position it names); envelopes go to current members under their
 * chain key or to the current recovery key, and are insert-or-ignore; a new
 * recovery record drops the old passphrase's envelopes; `e2eHead` is served
 * on `/chain` and `/e2e` and pushed to `e2e1` registry sockets only.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import keys from "../../../../protocol/vectors/e2e-keys-v1.json";
import {
  akRecordSigningBytes,
  envelopeSigningBytes,
  policySigningBytes,
  recoverySigningBytes,
  type AkRecord,
  type KeyEnvelope,
  type PolicyRecord,
  type RecoveryRecord
} from "../../src/e2e/e2e-records";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { TrustRoom } from "../../src/trust/trust-room";
import { bump, device, randomB64url, randomHex, sign, until } from "./e2e-support";

const room = (name: string) => env.TRUST.get(env.TRUST.idFromName(name));
const call = (stub: DurableObjectStub | TrustRoom, method: string, path: string, body?: unknown) =>
  stub.fetch(
    new Request(`https://trust${path}`, {
      method,
      headers: { [AUTH_USER_HEADER]: "alice" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) })
    })
  );

const entries = keys.chain.entries;
const [V1, V2] = keys.records.map((r) => r.record as AkRecord);
const envelopesOf = (version: number) => keys.envelopes.map((e) => e.envelope as KeyEnvelope).filter((e) => e.version === version);
const RECOVERY = keys.recovery.record.record as RecoveryRecord;
const [POLICY1, POLICY2] = keys.policy.records.map((r) => r.record as PolicyRecord);
const refusal = (name: string) => keys.refusals.find((r) => r.name === name)!.item;

/** A TrustRoom holding the first `length` vector chain entries. */
const withChain = async (name: string, length = entries.length) => {
  const stub = room(name);
  for (const entry of entries.slice(0, length)) expect((await call(stub, "POST", "/chain", { entry })).status).toBe(200);
  return stub;
};

/** The vector story up to AK v1: chain before the removal, v1 for a, b and
 * the phone (the receive-only member's and the recovery envelope come later). */
const withV1 = async (name: string) => {
  const stub = await withChain(name, keys.chain.beforeRemoval);
  const posted = await call(stub, "POST", "/e2e/keys", {
    expect: 0, key: V1, envelopes: envelopesOf(1).filter((e) => e.to !== "recovery" && e.to !== "device-r")
  });
  expect(await posted.json()).toEqual({ head: { keys: 1, recoveryRev: 0, policyRev: 0, rev: 1 } });
  return stub;
};

const resignEnvelope = async (base: KeyEnvelope, change: Partial<KeyEnvelope>, by: Parameters<typeof sign>[0] = "device-a") => {
  const e = { ...base, ...change, by } as KeyEnvelope;
  return { ...e, sig: await sign(by, envelopeSigningBytes(e)) };
};

describe("TrustRoom e2e records", () => {
  it("serves an empty state with the rollout switch and the head on /chain", async () => {
    const stub = await withChain("e2e-empty", 1);
    expect(await (await call(stub, "GET", "/e2e")).json()).toEqual({
      head: { keys: 0, recoveryRev: 0, policyRev: 0, rev: 0 }, keys: [], envelopes: [], recovery: null, policy: null, newChats: "off"
    });
    expect(await (await call(stub, "GET", "/chain")).json()).toMatchObject({ e2eHead: { keys: 0, rev: 0 } });
    await runInDurableObject(room("e2e-switch"), async (_instance, state) => {
      for (const [raw, expected] of [["manual", "manual"], ["auto", "auto"], ["on", "off"], [undefined, "off"]] as const) {
        const trust = new TrustRoom(state, { ...env, E2E_NEW_CHATS: raw } as unknown as Env);
        expect(((await (await call(trust, "GET", "/e2e")).json()) as { newChats: string }).newChats).toBe(expected);
      }
    });
  });

  it("mints versions by compare-and-swap: a stale expect and the loser of a race get 409 with the head", async () => {
    const stub = await withChain("e2e-cas", keys.chain.beforeRemoval);
    const body = { expect: 0, key: V1, envelopes: [] };
    const raced = await Promise.all([call(stub, "POST", "/e2e/keys", body), call(stub, "POST", "/e2e/keys", body)]);
    expect(raced.map((r) => r.status).sort()).toEqual([200, 409]);
    const loser = raced.find((r) => r.status === 409)!;
    expect(await loser.json()).toEqual({ error: "conflict", head: { keys: 1, recoveryRev: 0, policyRev: 0, rev: 1 } });
    // v2 names chain position 7: the removal has to be in the Edge's chain.
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 1, key: V2 })).json()).toMatchObject({ reason: "chain_behind" });
    expect((await call(stub, "POST", "/chain", { entry: entries[6] })).status).toBe(200);
    expect((await call(stub, "POST", "/e2e/keys", { expect: 0, key: V2 })).status).toBe(409);
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 1, key: V1 })).json()).toMatchObject({ reason: "version" });
    expect((await call(stub, "POST", "/e2e/keys", { expect: 1, key: V2, envelopes: envelopesOf(2).filter((e) => e.to !== "recovery") })).status).toBe(200);
    const served = (await (await call(stub, "GET", "/e2e")).json()) as { keys: AkRecord[]; envelopes: KeyEnvelope[] };
    expect(served.keys).toEqual([V1, V2]);
    expect(served.envelopes.map((e) => `${e.version}:${e.to}`)).toEqual(["2:device-a", "2:device-r", "2:ios-3fa94c21"]);
  });

  it("refuses AK records that aren't signed by a current full-control member at their chain position", async () => {
    const stub = await withChain("e2e-signers");
    const atV1 = await withChain("e2e-signers-v1");
    expect((await call(atV1, "POST", "/e2e/keys", { expect: 0, key: V1 })).status).toBe(200);
    for (const [name, reason] of [
      ["record minted by the receive-only member", "signer_receive_only"],
      ["record minted by the removed desktop after its removal", "signer_not_member"],
      ["record minted by a device outside the group", "signer_not_member"],
      ["record naming A but signed by the phone", "bad_signature"]
    ] as const) {
      const record = refusal(name) as AkRecord;
      const refused = await call(record.version === 1 ? stub : atV1, "POST", "/e2e/keys", { expect: record.version - 1, key: record });
      expect(refused.status, name).toBe(400);
      expect(await refused.json(), name).toMatchObject({ error: "invalid", reason });
    }
    // The removed desktop was a member at position 6; the Edge still takes
    // nothing new from it.
    const removed = { ...V1, by: "device-b" } as AkRecord;
    const signed = { ...removed, sig: await sign("device-b", akRecordSigningBytes(removed)) };
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 0, key: signed })).json()).toMatchObject({ reason: "signer_not_member" });
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 0, key: { ...V1, sig: "00".repeat(64) } })).json()).toMatchObject({ reason: "bad_signature" });
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 0, key: { v: 2 } })).json()).toMatchObject({ reason: "malformed key record" });
    // A newer version may not name an older chain position than the last.
    expect((await call(stub, "POST", "/e2e/keys", { expect: 0, key: V1 })).status).toBe(200);
    const older = { ...V2, chainSeq: 5 } as AkRecord;
    const olderSigned = { ...older, sig: await sign("device-a", akRecordSigningBytes(older)) };
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 1, key: olderSigned })).json()).toMatchObject({ reason: "chain_regression" });
    expect(await (await call(stub, "GET", "/e2e")).json()).toMatchObject({ head: { keys: 1 } });
  });

  it("keeps envelopes insert-or-ignore and checks writer and recipient against the current chain", async () => {
    const stub = await withV1("e2e-envelopes");
    const toPhone = envelopesOf(1).find((e) => e.to === "ios-3fa94c21")!;
    // Stored already: ignored. A different body for the same slot: ignored too.
    expect(await (await call(stub, "PUT", "/e2e/envelopes", { envelopes: [toPhone] })).json()).toMatchObject({ ok: true, inserted: 0, head: { rev: 1 } });
    const replacement = await resignEnvelope(toPhone, { at: toPhone.at + 99, enc: randomHex(32), ct: randomB64url(48) });
    expect(await (await call(stub, "PUT", "/e2e/envelopes", { envelopes: [replacement] })).json()).toMatchObject({ inserted: 0 });
    const served = (await (await call(stub, "GET", "/e2e")).json()) as { envelopes: KeyEnvelope[] };
    expect(served.envelopes.find((e) => e.to === "ios-3fa94c21")).toEqual(toPhone);

    expect((await call(stub, "POST", "/chain", { entry: entries[6] })).status).toBe(200);
    // The owner allows the receive-only member: any full-control key holder,
    // the phone included, writes its envelope.
    const allowR = envelopesOf(1).find((e) => e.to === "device-r")!;
    const phoneWrites = await resignEnvelope(allowR, { at: allowR.at + 1 }, "ios-3fa94c21");
    const cases: [string, unknown, string][] = [
      ["to the removed desktop", await resignEnvelope(envelopesOf(1).find((e) => e.to === "device-b")!, { at: 7 }), "recipient_not_member"],
      ["to the phone under another key", await resignEnvelope(toPhone, { toKey: randomHex(32) }), "wrong_recipient_key"],
      ["written by the receive-only member", await resignEnvelope(toPhone, { toKey: device("ios-3fa94c21").public.dhPub, at: 8 }, "device-r"), "signer_receive_only"],
      ["written by the removed desktop", await resignEnvelope(toPhone, { at: 9 }, "device-b"), "signer_not_member"],
      ["for a version that doesn't exist", await resignEnvelope(toPhone, { version: 5 }), "unknown_version"],
      ["to recovery without a recovery record", envelopesOf(1).find((e) => e.to === "recovery")!, "no_recovery_record"],
      ["with a forged signature", { ...toPhone, sig: "00".repeat(64) }, "bad_signature"],
      ["malformed", { v: 1 }, "malformed envelope"]
    ];
    for (const [name, envelope, reason] of cases) {
      const refused = await call(stub, "PUT", "/e2e/envelopes", { envelopes: [phoneWrites, envelope] });
      expect(refused.status, name).toBe(400);
      expect(await refused.json(), name).toEqual({ error: "invalid", reason, index: 1 });
    }
    // A refused batch stored nothing; the valid one alone is new.
    expect(await (await call(stub, "PUT", "/e2e/envelopes", { envelopes: [phoneWrites] })).json()).toMatchObject({ inserted: 1, head: { rev: 2 } });
    expect(await (await call(stub, "PUT", "/e2e/envelopes", { envelopes: [allowR] })).json()).toMatchObject({ inserted: 0, head: { rev: 2 } });
  });

  it("replaces the recovery record by compare-and-swap and drops the old passphrase's envelopes", async () => {
    const stub = await withV1("e2e-recovery");
    const toRecovery = envelopesOf(1).find((e) => e.to === "recovery")!;
    expect(await (await call(stub, "PUT", "/e2e/recovery", { expectRev: 0, recovery: RECOVERY })).json()).toMatchObject({ reason: "recovery_envelope_missing" });
    const notRecovery = envelopesOf(1).find((e) => e.to === "device-a")!;
    expect(await (await call(stub, "PUT", "/e2e/recovery", { expectRev: 0, recovery: RECOVERY, envelopes: [notRecovery] })).json()).toMatchObject({ reason: "not_recovery" });
    const put = await call(stub, "PUT", "/e2e/recovery", { expectRev: 0, recovery: RECOVERY, envelopes: [toRecovery] });
    expect(await put.json()).toEqual({ rev: 1, head: { keys: 1, recoveryRev: 1, policyRev: 0, rev: 2 } });
    expect((await call(stub, "PUT", "/e2e/recovery", { expectRev: 0, recovery: RECOVERY, envelopes: [toRecovery] })).status).toBe(409);

    // Change of passphrase: a new key pair, rev 2, an envelope to its key.
    const changed = { ...RECOVERY, rev: 2, pub: randomHex(32), at: RECOVERY.at + 1 } as RecoveryRecord;
    const signed = { ...changed, sig: await sign("device-a", recoverySigningBytes(changed)) };
    const sealed = await resignEnvelope(toRecovery, { toKey: changed.pub, enc: randomHex(32), ct: randomB64url(48) });
    const wrongKey = await resignEnvelope(toRecovery, { toKey: randomHex(32) });
    expect(await (await call(stub, "PUT", "/e2e/recovery", { expectRev: 1, recovery: signed, envelopes: [wrongKey] })).json()).toMatchObject({ reason: "wrong_recovery_key" });
    expect((await call(stub, "PUT", "/e2e/recovery", { expectRev: 1, recovery: signed, envelopes: [sealed] })).status).toBe(200);
    const served = (await (await call(stub, "GET", "/e2e")).json()) as { recovery: RecoveryRecord; envelopes: KeyEnvelope[] };
    expect(served.recovery).toEqual(signed);
    expect(served.envelopes.filter((e) => e.to === "recovery")).toEqual([sealed]);

    // Re-signing the same content (its signer left full control) keeps the key's envelope.
    const resigned = { ...signed, rev: 3, by: "ios-3fa94c21", at: signed.at + 1 } as RecoveryRecord;
    const byPhone = { ...resigned, sig: await sign("ios-3fa94c21", recoverySigningBytes(resigned)) };
    expect((await call(stub, "PUT", "/e2e/recovery", { expectRev: 2, recovery: byPhone })).status).toBe(200);
    // Signed by the receive-only member: refused.
    const byR = { ...resigned, rev: 4, by: "device-r" } as RecoveryRecord;
    expect(await (await call(stub, "PUT", "/e2e/recovery", { expectRev: 3, recovery: { ...byR, sig: await sign("device-r", recoverySigningBytes(byR)) } })).json())
      .toMatchObject({ reason: "signer_receive_only" });
    // A rotation re-seals to the current recovery key only.
    expect((await call(stub, "POST", "/chain", { entry: entries[6] })).status).toBe(200);
    const v2Recovery = envelopesOf(2).find((e) => e.to === "recovery")!;
    expect(await (await call(stub, "POST", "/e2e/keys", { expect: 1, key: V2, envelopes: [v2Recovery] })).json()).toMatchObject({ reason: "wrong_recovery_key" });
  });

  it("revises the policy by compare-and-swap, signed by a current full-control member", async () => {
    const stub = await withChain("e2e-policy");
    expect(await (await call(stub, "PUT", "/e2e/policy", { expectRev: 0, policy: POLICY1 })).json()).toEqual({ rev: 1, head: { keys: 0, recoveryRev: 0, policyRev: 1, rev: 1 } });
    expect((await call(stub, "PUT", "/e2e/policy", { expectRev: 0, policy: POLICY2 })).status).toBe(409);
    expect(await (await call(stub, "PUT", "/e2e/policy", { expectRev: 1, policy: POLICY1 })).json()).toMatchObject({ reason: "rev" });
    expect(await (await call(stub, "PUT", "/e2e/policy", { expectRev: 1, policy: refusal("policy record signed by the receive-only member") })).json())
      .toMatchObject({ reason: expect.stringMatching(/rev|signer_receive_only/) });
    const byR = { ...POLICY2, by: "device-r" } as PolicyRecord;
    expect(await (await call(stub, "PUT", "/e2e/policy", { expectRev: 1, policy: { ...byR, sig: await sign("device-r", policySigningBytes(byR)) } })).json())
      .toMatchObject({ reason: "signer_receive_only" });
    expect((await call(stub, "PUT", "/e2e/policy", { expectRev: 1, policy: POLICY2 })).status).toBe(200);
    expect(await (await call(stub, "GET", "/e2e")).json()).toMatchObject({ policy: POLICY2, head: { policyRev: 2 } });
  });

  it("answers 404, 405 and 413 at the edges of the routes", async () => {
    const stub = await withChain("e2e-edges", 1);
    expect((await call(stub, "GET", "/e2e/unknown")).status).toBe(404);
    expect((await call(stub, "GET", "/e2e/keys")).status).toBe(405);
    expect((await call(stub, "PUT", "/e2e/keys", {})).status).toBe(405);
    expect((await call(stub, "PUT", "/e2e/envelopes", "x".repeat(70_000))).status).toBe(413);
    expect(await (await call(stub, "PUT", "/e2e/envelopes", [])).json()).toMatchObject({ reason: "malformed body" });
    expect(await (await call(stub, "PUT", "/e2e/envelopes", { envelopes: new Array(65).fill({}) })).json()).toMatchObject({ reason: "too many envelopes" });
  });
});

describe("TrustRoom → RegistryRoom e2e head", () => {
  const registry = (name: string) => env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(name));
  const trustRoom = (user: string) => env.TRUST_ROOMS.get(env.TRUST_ROOMS.idFromName(`t1/${user}`));
  const join = async (user: string, caps: string[]) => {
    const response = await registry(`reg1/org/${user}`).fetch(`https://registry/ws?org=org&device=d`, {
      headers: { Upgrade: "websocket", [AUTH_USER_HEADER]: user }
    });
    const ws = response.webSocket!;
    const frames: Record<string, unknown>[] = [];
    ws.addEventListener("message", (event) => {
      frames.push(JSON.parse(event.data as string));
      bump();
    });
    ws.accept();
    ws.send(JSON.stringify({ t: "hello", cursor: null, device: `d-${caps.join("-") || "none"}`, caps }));
    return { frames, close: () => ws.close(1000, "bye"), send: (frame: unknown) => ws.send(JSON.stringify(frame)) };
  };
  const owner = (user: string, method: string, path: string, body?: unknown) =>
    trustRoom(user).fetch(new Request(`https://trust${path}`, {
      method, headers: { [AUTH_USER_HEADER]: user }, ...(body === undefined ? {} : { body: JSON.stringify(body) })
    }));

  it("pushes an e2e change to e2e1 sockets only, and serves the head in their state", async () => {
    const user = "erin";
    for (const entry of entries) expect((await owner(user, "POST", "/chain", { entry })).status).toBe(200);
    const e2e = await join(user, ["trust", "e2e1"]);
    // Its hello subscribed the registry at the TrustRoom, which answered with both heads.
    await until(() => e2e.frames.some((f) => f.t === "trust" && (f.e2e as { rev: number } | undefined)?.rev === 0));
    const trust = await join(user, ["trust"]);
    await until(() => trust.frames.some((f) => f.t === "state"));
    const trustFrames = trust.frames.length;

    expect((await owner(user, "PUT", "/e2e/policy", { expectRev: 0, policy: POLICY1 })).status).toBe(200);
    await until(() => e2e.frames.some((f) => f.t === "trust" && (f.e2e as { rev: number } | undefined)?.rev === 1));
    expect(e2e.frames.filter((f) => f.t === "trust").at(-1)).toEqual({
      t: "trust", length: entries.length, e2e: { keys: 0, recoveryRev: 0, policyRev: 1, rev: 1 }
    });
    // Barrier, not a wait: a probe on the trust-only socket is answered after
    // the push was handled (the e2e socket has it), on the same socket, so
    // anything that push had sent this socket would come before the answer.
    trust.send({ t: "probe" });
    await until(() => trust.frames.some((f) => f.t === "probe-ok"));
    expect(trust.frames.slice(trustFrames).map((f) => f.t)).toEqual(["probe-ok"]);

    const late = await join(user, ["trust", "e2e1"]);
    const lateTrust = await join(user, ["trust"]);
    await until(() => late.frames.some((f) => f.t === "state"));
    await until(() => lateTrust.frames.some((f) => f.t === "state"));
    expect(late.frames.find((f) => f.t === "state")).toMatchObject({ trust: { length: entries.length, e2e: { policyRev: 1, rev: 1 } } });
    expect(lateTrust.frames.find((f) => f.t === "state")).toMatchObject({ trust: { length: entries.length } });
    expect((lateTrust.frames.find((f) => f.t === "state")!.trust as Record<string, unknown>).e2e).toBeUndefined();
    for (const socket of [e2e, trust, late, lateTrust]) socket.close();
  });
});
