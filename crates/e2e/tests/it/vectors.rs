//! Builds `protocol/vectors/e2e-keys-v1.json` and
//! `protocol/vectors/e2e-rows-v1.json`, which the iOS client (Swift) and,
//! for headers and records, the Edge (TypeScript) run, and fails when a
//! committed file differs. Everything is deterministic: Ed25519 signatures
//! are, nonces are fixed, and HPKE's ephemeral key is `DeriveKeyPair(ikmE)`
//! of a fixed `ikmE` (CryptoKit can't take one, so Swift opens these and
//! round-trips its own). Regenerate with
//! `UPDATE_VECTORS=1 cargo test -p cypher-e2e --test it vectors`.

use cypher_e2e::envelope::{
    self, CHECKPOINT_ID_LEN, ROOM, checkpoint_plaintext, frontier_plaintext, parse_checkpoint,
    parse_frontier, same_checkpoint, seal_with_nonce, sealed_field_units,
};
use cypher_e2e::fields::{self, KeyOf, SEALED_FIELDS, StandIn};
use cypher_e2e::keys::{self, hpke_info, hpke_open, hpke_seal, x25519_public};
use cypher_e2e::policy::{self, ReadinessInput};
use cypher_e2e::recovery::{self, argon2id};
use cypher_e2e::wrap::{unwrap_key, wrap_key_with_nonce};
use cypher_e2e::{
    AccountKey, AkRecord, AkRecords, Binding, ChainState, ContentKey, Header, KdfParams,
    KeyEnvelope, KeyRing, Kind, NewChats, PolicyRecord, RECOVERY, RecoveryKey, RecoveryRecord,
    Refusal, RowKey,
};
use cypher_trust::{DeviceKeys, TrustChain, TrustEntry};
use serde_json::{Map, Value, json};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

fn fill<const N: usize>(n: u8) -> [u8; N] {
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = n.wrapping_mul(31).wrapping_add(i as u8);
    }
    out
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<_, _> =
                map.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

struct Device {
    keys: DeviceKeys,
    name: &'static str,
    sign: [u8; 32],
    dh: [u8; 32],
}

fn device(id: &str, name: &'static str, n: u8) -> Device {
    let (sign, dh) = (fill(n), fill(n + 100));
    Device {
        keys: DeviceKeys::from_secrets(id.into(), sign, dh),
        name,
        sign,
        dh,
    }
}

fn device_json(d: &Device) -> Value {
    json!({
        "id": d.keys.device_id,
        "name": d.name,
        "signSecret": hex(&d.sign),
        "dhSecret": hex(&d.dh),
        "public": d.keys.public(d.name),
    })
}

const AT: u64 = 1_764_400_000_000;

/// The group of the key vectors: desktop A founds it, adds desktop B, the
/// iPhone P and the shared box R, turns on "Only paired devices" and makes
/// R receive-only (entries 0–5). Entry 6 removes B.
struct World {
    a: Device,
    b: Device,
    p: Device,
    r: Device,
    x: Device,
    entries: Vec<TrustEntry>,
    /// Before B's removal (6 entries) and after (7).
    before: ChainState,
    after: ChainState,
    v1: AccountKey,
    v2: AccountKey,
    record1: AkRecord,
    record2: AkRecord,
    recovery_key: RecoveryKey,
    recovery_record: RecoveryRecord,
}

const PASSPHRASE: &str = "  correct　horse\tbattery 钉子 ";
const WRONG_PASSPHRASE: &str = "correct horse battery staple";

fn world() -> World {
    let a = device("device-a", "Studio Mac", 1);
    let b = device("device-b", "Build Box", 2);
    let p = device("ios-3fa94c21", "iPhone", 3);
    let r = device("device-r", "CI Runner", 4);
    let x = device("device-x", "Stranger", 5);
    let mut chain = TrustChain::genesis(&a.keys, a.name, AT).unwrap();
    for (i, d) in [&b, &p, &r].into_iter().enumerate() {
        let entry = chain
            .propose_add(&a.keys, d.keys.public(d.name), AT + 1 + i as u64)
            .unwrap();
        chain.append(entry).unwrap();
    }
    chain
        .append(chain.propose_policy(&a.keys, true, AT + 4).unwrap())
        .unwrap();
    chain
        .append(
            chain
                .propose_role(&a.keys, "device-r", true, AT + 5)
                .unwrap(),
        )
        .unwrap();
    let before = ChainState::new(&chain);
    chain
        .append(chain.propose_remove(&a.keys, "device-b", AT + 6).unwrap())
        .unwrap();
    let after = ChainState::new(&chain);
    let v1 = AccountKey::from_bytes(1, fill(201));
    let v2 = AccountKey::from_bytes(2, fill(202));
    let record1 = AkRecord::mint_with_nonce(&a.keys, &before, &v1, None, AT + 10, [0; 12]).unwrap();
    let record2 =
        AkRecord::mint_with_nonce(&a.keys, &after, &v2, Some(&v1), AT + 20, fill(12)).unwrap();
    let kdf = KdfParams::with_salt(fill(13));
    let recovery_key = RecoveryKey::derive(PASSPHRASE, &kdf).unwrap();
    let recovery_record =
        RecoveryRecord::create(&a.keys, 1, kdf, recovery_key.public(), AT + 11).unwrap();
    World {
        a,
        b,
        p,
        r,
        x,
        entries: chain.entries().to_vec(),
        before,
        after,
        v1,
        v2,
        record1,
        record2,
        recovery_key,
        recovery_record,
    }
}

impl World {
    /// The published envelopes: v1 by A to A, B, P and recovery, then to R
    /// (the owner allowed it); v2 (after B's removal) by A to the v1
    /// recipients still members (A, P, R) and recovery.
    fn envelopes(&self) -> Vec<(KeyEnvelope, String)> {
        let mut out = Vec::new();
        let mut n = 30u8;
        let mut seal = |ak: &AccountKey, to: &str, to_key: [u8; 32], at: u64| {
            n += 1;
            let envelope =
                KeyEnvelope::seal_with_ikm(&self.a.keys, ak, to, to_key, at, fill(n)).unwrap();
            out.push((envelope, to.to_string()));
        };
        for d in [&self.a, &self.b, &self.p] {
            seal(&self.v1, &d.keys.device_id, d.keys.dh_public(), AT + 12);
        }
        seal(&self.v1, RECOVERY, self.recovery_key.public(), AT + 12);
        seal(&self.v1, "device-r", self.r.keys.dh_public(), AT + 13);
        for d in [&self.a, &self.p, &self.r] {
            seal(&self.v2, &d.keys.device_id, d.keys.dh_public(), AT + 21);
        }
        seal(&self.v2, RECOVERY, self.recovery_key.public(), AT + 21);
        out
    }

    fn device(&self, id: &str) -> &Device {
        [&self.a, &self.b, &self.p, &self.r, &self.x]
            .into_iter()
            .find(|d| d.keys.device_id == id)
            .unwrap()
    }
}

fn refusal_case(name: &str, check: &str, item: Value, extra: Value, reason: Refusal) -> Value {
    let mut case = json!({ "name": name, "check": check, "item": item, "reason": reason.reason() });
    if let Value::Object(extra) = extra {
        case.as_object_mut().unwrap().extend(extra);
    }
    case
}

fn resign_record(record: &AkRecord, by: &DeviceKeys) -> AkRecord {
    let mut record = record.clone();
    record.by = by.device_id.clone();
    record.sig = by.sign_e2e(&record.signing_bytes()).unwrap();
    record
}

fn build_keys() -> Value {
    let w = world();
    let records = AkRecords::verify(&w.after, vec![w.record1.clone(), w.record2.clone()]).unwrap();
    let envelopes = w.envelopes();

    // Records.
    let record_json = |record: &AkRecord, nonce: [u8; 12]| {
        json!({
            "record": record,
            "signingBytes": hex(&record.signing_bytes()),
            "ringNonce": record.prev.map(|_| hex(&nonce)),
        })
    };

    // Envelopes, and what each opens to.
    let mut envelope_cases = Vec::new();
    for (n, (envelope, opener)) in envelopes.iter().enumerate() {
        let record = records.get(envelope.version).unwrap();
        envelope.verify(&w.after, record).unwrap();
        let secret = if opener == RECOVERY {
            w.recovery_key.secret_for_tests()
        } else {
            w.device(opener).dh
        };
        let key = envelope.open(&secret, record).unwrap();
        envelope_cases.push(json!({
            "envelope": envelope,
            "signingBytes": hex(&envelope.signing_bytes()),
            "info": hex(&hpke_info(envelope.version, &envelope.to, &envelope.to_key)),
            "ikmE": hex(&fill::<32>(31 + n as u8)),
            "opener": opener,
            "key": hex(&key_bytes(&key)),
        }));
    }

    // Unlocking: the newest envelope, then the ring walk.
    let all: Vec<KeyEnvelope> = envelopes.iter().map(|(e, _)| e.clone()).collect();
    let mut unlocks = Vec::new();
    for (name, opener) in [
        ("the phone opens v2 and walks to v1", "ios-3fa94c21"),
        ("the removed desktop still opens only v1", "device-b"),
        ("the allowed receive-only box opens v2", "device-r"),
        ("the recovery key opens v2", RECOVERY),
    ] {
        let ring = if opener == RECOVERY {
            KeyRing::unlock_recovery(&w.recovery_key, &w.after, &records, &all).unwrap()
        } else {
            KeyRing::unlock_device(&w.device(opener).keys, &w.after, &records, &all).unwrap()
        };
        let keys: Vec<Value> = ring
            .versions()
            .rev()
            .map(|v| json!({"version": v, "key": hex(&key_bytes(ring.get(v).unwrap()))}))
            .collect();
        unlocks.push(json!({ "name": name, "opener": opener, "ring": keys }));
    }
    assert!(
        KeyRing::unlock_device(&w.x.keys, &w.after, &records, &all).unwrap_err()
            == Refusal::NoEnvelope
    );

    // Who is owed what, and what a rotation seals to.
    let handover_due: Vec<String> = keys::envelopes_due(&w.before, 1, &[])
        .into_iter()
        .map(|r| r.id)
        .collect();
    let mut ring = KeyRing::default();
    ring.insert(w.v1.clone());
    let v1_records = AkRecords::verify(&w.after, vec![w.record1.clone()]).unwrap();
    let v1_envelopes: Vec<KeyEnvelope> = all.iter().filter(|e| e.version == 1).cloned().collect();
    assert!(v1_records.rotation_due(&w.after));
    assert!(!records.rotation_due(&w.after));
    let rotation = keys::rotate(
        &w.a.keys,
        &w.after,
        &ring,
        &v1_records,
        &v1_envelopes,
        Some(&w.recovery_record),
        AT + 20,
    )
    .unwrap();
    let mut rotated: Vec<&str> = rotation.envelopes.iter().map(|e| e.to.as_str()).collect();
    rotated.sort();
    let mut published: Vec<&str> = all
        .iter()
        .filter(|e| e.version == 2)
        .map(|e| e.to.as_str())
        .collect();
    published.sort();
    assert_eq!(
        rotated, published,
        "the vectors' v2 recipients are rotate()'s"
    );

    // RFC 9180 A.2.1 (base mode, this suite), first encryption.
    let rfc = json!({
        "skRm": "8057991eef8f1f1af18f4a9491d16a1ce333f695d4db8e38da75975c4478e0fb",
        "pkRm": "4310ee97d88cc1f088a5576c77ab0cf5c3ac797f3d95139c6c84b5429c59662a",
        "ikmE": "909a9b35d3dc4713a5e72a4da274b55d3d3821a37e5d099e74a647db583a904b",
        "enc": "1afa08d3dec047a643885163f1180476fa7ddb54c6a8029ea33f95796bf2ac4a",
        "info": "4f6465206f6e2061204772656369616e2055726e",
        "aad": "436f756e742d30",
        "pt": "4265617574792069732074727574682c20747275746820626561757479",
        "ct": "1c5250d8034ec2b784ba2cfd69dbdb8af406cfe3ff938e131f0def8c8b60b4db21993c62ce81883d2dd1b51a28",
    });
    let s = |k: &str| unhex(rfc[k].as_str().unwrap());
    let (enc, ct) = hpke_seal(
        &s("pkRm").try_into().unwrap(),
        &s("info"),
        &s("aad"),
        &s("pt"),
        Some(s("ikmE").try_into().unwrap()),
    )
    .unwrap();
    assert_eq!(hex(&enc), rfc["enc"]);
    assert_eq!(hex(&ct), rfc["ct"]);
    assert_eq!(
        *hpke_open(
            &s("skRm").try_into().unwrap(),
            &enc,
            &s("info"),
            &s("aad"),
            &ct
        )
        .unwrap(),
        s("pt")
    );
    assert_eq!(
        x25519_public(&s("skRm").try_into().unwrap()).to_vec(),
        s("pkRm")
    );

    // Recovery.
    let rfc9106 = {
        let mut tag = [0u8; 32];
        argon2id(&[1; 32], &[2; 16], &[3; 8], &[4; 12], 32, 3, 4, &mut tag).unwrap();
        assert_eq!(
            hex(&tag),
            "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659",
            "RFC 9106 §5.3"
        );
        json!({
            "password": hex(&[1; 32]), "salt": hex(&[2; 16]), "secret": hex(&[3; 8]),
            "ad": hex(&[4; 12]), "m": 32, "t": 3, "p": 4, "tag": hex(&tag),
        })
    };
    let passphrases: Vec<Value> = [
        (
            "trims and collapses whitespace",
            "  correct\t horse\n\nbattery  ",
        ),
        (
            "ideographic space and full-width letters fold",
            "ｐａｓｓ\u{3000}ｗｏｒｄ ｐｈｒａｓｅ",
        ),
        (
            "no-break and em spaces fold",
            "\u{a0}one\u{2003}two\u{a0}three four\u{a0}",
        ),
        (
            "a decomposed accent composes",
            "cafe\u{301} au lait, s'il vous plaît",
        ),
        ("CJK passes through", " 这是一个很长的恢复密码短语 "),
        ("half-width katakana fold to full-width", "ﾊﾟｽﾜｰﾄﾞ ﾌﾚｰｽﾞ です"),
        ("eleven characters are too short", "abc def ghi"),
        ("twelve characters are enough", "abc def ghij"),
        ("CJK counts scalar values", "一二三四五六七八九十十一"),
        ("the suggestion's shape", "7K3M-QX9P-ABCD-EFGH-JKMN"),
    ]
    .into_iter()
    .map(|(name, input)| {
        let normalized = recovery::normalize(input);
        json!({
            "name": name,
            "input": input,
            "normalized": normalized,
            "valid": recovery::validate(input).is_ok(),
        })
    })
    .collect();
    let seed = recovery::derive_seed(PASSPHRASE, &w.recovery_record.kdf).unwrap();
    let derivation = json!({
        "passphrase": PASSPHRASE,
        "normalized": recovery::normalize(PASSPHRASE),
        "kdf": w.recovery_record.kdf,
        "seed": hex(&*seed),
        "secret": hex(&w.recovery_key.secret_for_tests()),
        "public": hex(&w.recovery_key.public()),
    });
    assert_eq!(
        w.recovery_record.unlock(WRONG_PASSPHRASE).unwrap_err(),
        Refusal::WrongPassphrase
    );
    w.recovery_record.verify(&w.after).unwrap();

    // Policy.
    let policy_on = PolicyRecord::create(&w.a.keys, 1, NewChats::Encrypted, AT + 30, AT + 30);
    let policy_off = PolicyRecord::create(&w.p.keys, 2, NewChats::Plain, AT + 30, AT + 40);
    policy_on.verify(&w.after).unwrap();
    policy_off.verify(&w.after).unwrap();

    // Refusals.
    let r1 = &w.record1;
    let mut refusals = vec![
        refusal_case(
            "record minted by the receive-only member",
            "record",
            to_json(&resign_record(r1, &w.r.keys)),
            json!({}),
            Refusal::SignerReceiveOnly,
        ),
        refusal_case(
            "record minted by the removed desktop after its removal",
            "record",
            to_json(&resign_record(&w.record2, &w.b.keys)),
            json!({}),
            Refusal::SignerNotMember,
        ),
        refusal_case(
            "record minted by a device outside the group",
            "record",
            to_json(&resign_record(r1, &w.x.keys)),
            json!({}),
            Refusal::SignerNotMember,
        ),
        refusal_case(
            "record naming A but signed by the phone",
            "record",
            {
                let mut forged = r1.clone();
                forged.sig = w.p.keys.sign_e2e(&forged.signing_bytes()).unwrap();
                to_json(&forged)
            },
            json!({}),
            Refusal::BadSignature,
        ),
        refusal_case(
            "record from a chain longer than the reader's",
            "record",
            {
                let mut ahead = r1.clone();
                ahead.chain_seq = 8;
                to_json(&resign_record(&ahead, &w.a.keys))
            },
            json!({}),
            Refusal::ChainBehind,
        ),
        refusal_case(
            "record of an unknown format",
            "record",
            {
                let mut v2 = r1.clone();
                v2.v = 2;
                to_json(&v2)
            },
            json!({}),
            Refusal::UnsupportedFormat,
        ),
        refusal_case(
            "envelope for v2 written by the removed desktop",
            "envelope",
            to_json(
                &KeyEnvelope::seal_with_ikm(
                    &w.b.keys,
                    &w.v2,
                    "device-b",
                    w.b.keys.dh_public(),
                    AT + 22,
                    fill(60),
                )
                .unwrap(),
            ),
            json!({}),
            Refusal::SignerNotMember,
        ),
        refusal_case(
            "envelope written by the receive-only member",
            "envelope",
            to_json(
                &KeyEnvelope::seal_with_ikm(
                    &w.r.keys,
                    &w.v1,
                    "device-r",
                    w.r.keys.dh_public(),
                    AT + 22,
                    fill(61),
                )
                .unwrap(),
            ),
            json!({}),
            Refusal::SignerReceiveOnly,
        ),
    ];
    // An envelope that opens but carries another key under v1's commitment.
    {
        let to_key = w.p.keys.dh_public();
        let info = hpke_info(1, "ios-3fa94c21", &to_key);
        let (enc, ct) =
            hpke_seal(&to_key, &info, &r1.commit, &fill::<32>(99), Some(fill(62))).unwrap();
        let mut envelope = all[2].clone();
        envelope.enc = enc;
        envelope.ct = ct.try_into().unwrap();
        envelope.sig = w.a.keys.sign_e2e(&envelope.signing_bytes()).unwrap();
        envelope.verify(&w.after, r1).unwrap();
        refusals.push(refusal_case(
            "envelope whose key doesn't match the record's commitment",
            "open",
            to_json(&envelope),
            json!({"opener": "ios-3fa94c21"}),
            Refusal::CommitMismatch,
        ));
    }
    refusals.push(refusal_case(
        "envelope opened by another device",
        "open",
        to_json(&all[2]),
        json!({"opener": "device-a"}),
        Refusal::WrongRecipient,
    ));
    {
        let mut tampered = all[2].clone();
        tampered.ct[0] ^= 1;
        refusals.push(refusal_case(
            "envelope with a tampered ciphertext",
            "open",
            to_json(&tampered),
            json!({"opener": "ios-3fa94c21"}),
            Refusal::EnvelopeOpenFailed,
        ));
    }
    refusals.push(refusal_case(
        "recovery record signed by the removed desktop",
        "recovery",
        to_json(
            &RecoveryRecord::create(
                &w.b.keys,
                2,
                w.recovery_record.kdf.clone(),
                w.recovery_key.public(),
                AT + 23,
            )
            .unwrap(),
        ),
        json!({}),
        Refusal::SignerNotMember,
    ));
    refusals.push(refusal_case(
        "policy record signed by the receive-only member",
        "policy",
        to_json(&PolicyRecord::create(
            &w.r.keys,
            3,
            NewChats::Plain,
            AT,
            AT + 24,
        )),
        json!({}),
        Refusal::SignerReceiveOnly,
    ));
    refusals.push(refusal_case(
        "wrong passphrase",
        "passphrase",
        to_json(&w.recovery_record),
        json!({"passphrase": WRONG_PASSPHRASE}),
        Refusal::WrongPassphrase,
    ));
    refusals.push(refusal_case(
        "passphrase too short",
        "passphrase",
        to_json(&w.recovery_record),
        json!({"passphrase": "short one"}),
        Refusal::PassphraseTooShort,
    ));
    // Every refusal holds in Rust.
    for case in &refusals {
        let got = check_refusal(&w, &records, case);
        assert_eq!(got, case["reason"].as_str().unwrap(), "{}", case["name"]);
    }

    json!({
        "about": "End-to-end keys (docs/design/e2e-chats.md §3, §8.2). Generated by crates/e2e/tests/it/vectors.rs. Byte strings are lowercase hex unless the record format says base64url.",
        "devices": [device_json(&w.a), device_json(&w.b), device_json(&w.p), device_json(&w.r), device_json(&w.x)],
        "chain": {
            "entries": w.entries,
            "beforeRemoval": w.before.len(),
        },
        "accountKeys": [
            {"version": 1, "key": hex(&key_bytes(&w.v1)), "commit": hex(&w.v1.commit())},
            {"version": 2, "key": hex(&key_bytes(&w.v2)), "commit": hex(&w.v2.commit())},
        ],
        "records": [record_json(&w.record1, [0; 12]), record_json(&w.record2, fill(12))],
        "envelopes": envelope_cases,
        "unlock": unlocks,
        "handover": {"version": 1, "chainLength": w.before.len(), "due": handover_due},
        "rotation": {"dueAtChainLength": w.after.len(), "recipients": rotated},
        "hpkeRfc9180": rfc,
        "recovery": {
            "rfc9106": rfc9106,
            "passphrases": passphrases,
            "derivation": derivation,
            "record": {"record": w.recovery_record, "signingBytes": hex(&w.recovery_record.signing_bytes())},
            "hkdfInfo": "cypher-e2e-recovery-x25519-v1",
        },
        "policy": {
            "records": [
                {"record": policy_on, "signingBytes": hex(&policy_on.signing_bytes())},
                {"record": policy_off, "signingBytes": hex(&policy_off.signing_bytes())},
            ],
            "readiness": readiness_cases(&w),
        },
        "refusals": refusals,
    })
}

fn key_bytes(key: &AccountKey) -> [u8; 32] {
    *key.secret()
}

fn check_refusal(w: &World, records: &AkRecords, case: &Value) -> &'static str {
    let item = case["item"].clone();
    let result = match case["check"].as_str().unwrap() {
        "record" => serde_json::from_value::<AkRecord>(item)
            .unwrap()
            .verify(&w.after)
            .map(|_| ()),
        "envelope" => {
            let envelope: KeyEnvelope = serde_json::from_value(item).unwrap();
            envelope.verify(&w.after, records.get(envelope.version).unwrap())
        }
        "open" => {
            let envelope: KeyEnvelope = serde_json::from_value(item).unwrap();
            let opener = w.device(case["opener"].as_str().unwrap());
            envelope
                .open(&opener.dh, records.get(envelope.version).unwrap())
                .map(|_| ())
        }
        "recovery" => serde_json::from_value::<RecoveryRecord>(item)
            .unwrap()
            .verify(&w.after),
        "policy" => serde_json::from_value::<PolicyRecord>(item)
            .unwrap()
            .verify(&w.after),
        "passphrase" => serde_json::from_value::<RecoveryRecord>(item)
            .unwrap()
            .unlock(case["passphrase"].as_str().unwrap())
            .map(|_| ()),
        other => panic!("unknown check {other}"),
    };
    result.err().map_or("ok", Refusal::reason)
}

fn readiness_cases(w: &World) -> Vec<Value> {
    let day = 24 * 60 * 60 * 1000;
    let now = AT + 100 * day;
    let member = |d: &Device, receive_only: bool| json!({"id": d.keys.device_id, "dhPub": hex(&d.keys.dh_public()), "receiveOnly": receive_only});
    let holder = |d: &Device, version: u32| json!({"to": d.keys.device_id, "toKey": hex(&d.keys.dh_public()), "version": version});
    let seen =
        |id: &str, ago: u64, caps: &[&str]| json!({"device": id, "at": now - ago, "caps": caps});
    let e2e: &[&str] = &["trust", "e2e1"];
    let old: &[&str] = &["trust"];
    let base = json!({
        "switch": "auto",
        "newestVersion": 2,
        "recovery": true,
        "members": [member(&w.a, false), member(&w.p, false), member(&w.r, true)],
        "removed": ["device-b"],
        "envelopes": [holder(&w.a, 2), holder(&w.p, 2)],
        "clients": [seen("device-a", day, e2e), seen("ios-3fa94c21", 2 * day, e2e)],
        "now": now,
    });
    let with = |name: &str, changes: Value| {
        let mut input = base.clone();
        for (k, v) in changes.as_object().unwrap() {
            input[k] = v.clone();
        }
        let parsed: ReadinessInput = serde_json::from_value(input.clone()).unwrap();
        json!({"name": name, "input": input, "expect": policy::readiness(&parsed)})
    };
    let clients = |extra: Vec<Value>| {
        let mut list = vec![
            seen("device-a", day, e2e),
            seen("ios-3fa94c21", 2 * day, e2e),
        ];
        list.extend(extra);
        Value::Array(list)
    };
    vec![
        with("every active device can read", json!({})),
        with("the switch is manual", json!({"switch": "manual"})),
        with(
            "no key and no recovery passphrase yet",
            json!({"newestVersion": null, "recovery": false, "envelopes": []}),
        ),
        with(
            "the phone runs an older Cypher",
            json!({"clients": [seen("device-a", day, e2e), seen("ios-3fa94c21", 3 * day, old)]}),
        ),
        with(
            "an iPhone outside the device group",
            json!({"clients": clients(vec![seen("ios-77aa0011", day, e2e)])}),
        ),
        with(
            "the receive-only box isn't allowed: it doesn't count",
            json!({"clients": clients(vec![seen("device-r", day, old)])}),
        ),
        with(
            "the allowed receive-only box runs an older Cypher",
            json!({
                "clients": clients(vec![seen("device-r", day, old)]),
                "envelopes": [holder(&w.a, 2), holder(&w.p, 2), holder(&w.r, 2)],
            }),
        ),
        with(
            "the removed desktop doesn't count",
            json!({"clients": clients(vec![seen("device-b", day, old)])}),
        ),
        with(
            "a device not seen for 30 days doesn't count",
            json!({"clients": clients(vec![seen("ios-77aa0011", 31 * day, old)])}),
        ),
        with(
            "the phone holds only the old version",
            json!({"envelopes": [holder(&w.a, 2), holder(&w.p, 1)]}),
        ),
        with(
            "an envelope to the member's old chain key",
            json!({"envelopes": [holder(&w.a, 2), {"to": "ios-3fa94c21", "toKey": hex(&w.x.keys.dh_public()), "version": 2}]}),
        ),
        with(
            "the newest hello of a device counts",
            json!({"clients": clients(vec![seen("ios-3fa94c21", 10 * day, old)])}),
        ),
    ]
}

// ── rows ────────────────────────────────────────────────────────────────────

fn content_key(n: u8) -> ContentKey {
    ContentKey::from_parts(fill(n), fill(n + 50))
}

fn key_json(name: &str, key: &ContentKey) -> Value {
    json!({"name": name, "id": hex(&key.id()), "key": hex(&*key.secret())})
}

/// The vectors name their keys: `ck` (a chat), `wk` (a workspace), `store`,
/// and `impostor` (the chat key's id with other bytes).
fn kname(key: &ContentKey) -> &'static str {
    ["ck", "wk", "store", "impostor"][[content_key(1), content_key(2), content_key(3), impostor()]
        .iter()
        .position(|k| k == key)
        .unwrap()]
}

fn impostor() -> ContentKey {
    ContentKey::from_parts(content_key(1).id(), fill(99))
}

fn binding_json(binding: &Binding) -> Value {
    match *binding {
        Binding::Row {
            chat_id,
            room,
            batch_id,
            device,
        } => {
            json!({"kind": "row", "chatId": chat_id, "room": room, "batchId": batch_id, "device": device})
        }
        Binding::Checkpoint {
            chat_id,
            room,
            seq_covered,
        } => {
            json!({"kind": "checkpoint", "chatId": chat_id, "room": room, "seqCovered": seq_covered})
        }
        Binding::Frontier {
            chat_id,
            room,
            seq_covered,
        } => {
            json!({"kind": "frontier", "chatId": chat_id, "room": room, "seqCovered": seq_covered})
        }
        Binding::Field {
            row_kind,
            row_id,
            field_name,
        } => {
            json!({"kind": "field", "rowKind": row_kind, "rowId": row_id, "fieldName": field_name})
        }
    }
}

fn binding_from(value: &Value) -> Binding<'_> {
    let s = |k: &str| value[k].as_str().unwrap();
    match s("kind") {
        "row" => Binding::Row {
            chat_id: s("chatId"),
            room: s("room"),
            batch_id: s("batchId"),
            device: s("device"),
        },
        "checkpoint" => Binding::Checkpoint {
            chat_id: s("chatId"),
            room: s("room"),
            seq_covered: value["seqCovered"].as_u64().unwrap(),
        },
        "frontier" => Binding::Frontier {
            chat_id: s("chatId"),
            room: s("room"),
            seq_covered: value["seqCovered"].as_u64().unwrap(),
        },
        "field" => Binding::Field {
            row_kind: s("rowKind"),
            row_id: s("rowId"),
            field_name: s("fieldName"),
        },
        other => panic!("{other}"),
    }
}

fn stand_in_json(stand_in: &StandIn) -> Value {
    let set = |set: &[(&str, &str)]| -> Value {
        Value::Object(
            set.iter()
                .map(|(k, v)| (k.to_string(), serde_json::from_str(v).unwrap()))
                .collect(),
        )
    };
    match *stand_in {
        StandIn::Text(text) => json!({"text": text}),
        StandIn::Null => json!({"null": true}),
        StandIn::Omit => json!({"omit": true}),
        StandIn::Json(literal) => json!({"value": serde_json::from_str::<Value>(literal).unwrap()}),
        StandIn::Keep { keep, set: s } => json!({"keep": keep, "set": set(s)}),
        StandIn::KeepEach { keep, set: s } => json!({"keepEach": keep, "set": set(s)}),
    }
}

fn table_json() -> Value {
    Value::Array(
        SEALED_FIELDS
            .iter()
            .map(|rule| {
                json!({
                    "kind": rule.kind,
                    "key": match rule.key {
                        KeyOf::Own => "own",
                        KeyOf::Chat => "chat",
                        KeyOf::Bot => "bot",
                        KeyOf::None => "none",
                    },
                    "sealed": rule.sealed.iter().map(|s| json!({"field": s.field, "standIn": stand_in_json(&s.stand_in)})).collect::<Vec<_>>(),
                    "plain": rule.plain,
                })
            })
            .collect(),
    )
}

fn nonce_for(field: &str) -> [u8; 12] {
    let mut out = [0u8; 12];
    for (i, b) in field.bytes().enumerate() {
        out[i % 12] ^= b;
    }
    out[11] ^= 0x5a;
    out
}

fn build_rows() -> Value {
    let ck = content_key(1);
    let wk = content_key(2);
    let other = content_key(3);
    // Same id as `ck`, other bytes: the "wrong key" case.
    let impostor = impostor();

    let checkpoint_id: [u8; CHECKPOINT_ID_LEN] = fill(70);
    let frontier = unhex("0100c0ffee0300000000000000");
    let snapshot = b"loro\x00snapshot bytes of the chat doc".to_vec();
    let checkpoint_plain = checkpoint_plaintext(&checkpoint_id, &frontier, &snapshot);
    let frontier_plain = frontier_plaintext(&checkpoint_id, &frontier);

    let row = Binding::Row {
        chat_id: "chat-7c1e",
        room: ROOM,
        batch_id: "b-01HZX3",
        device: "ios-3fa94c21",
    };
    let checkpoint = Binding::Checkpoint {
        chat_id: "chat-7c1e",
        room: ROOM,
        seq_covered: 412,
    };
    let frontier_b = Binding::Frontier {
        chat_id: "chat-7c1e",
        room: ROOM,
        seq_covered: 412,
    };
    let field = Binding::Field {
        row_kind: "chats",
        row_id: "chat-7c1e",
        field_name: "title",
    };
    let title_json = serde_json::to_vec(&json!("Fix the 登录 bug")).unwrap();
    let cases: Vec<(&str, Binding, &ContentKey, Vec<u8>)> = vec![
        ("row", row, &ck, b"loro\x00an update".to_vec()),
        ("checkpoint", checkpoint, &ck, checkpoint_plain.clone()),
        ("frontier", frontier_b, &ck, frontier_plain.clone()),
        ("field", field, &ck, title_json),
        ("empty row", row, &ck, Vec::new()),
    ];
    let mut seal = Vec::new();
    for (n, (name, binding, key, plaintext)) in cases.iter().enumerate() {
        let nonce: [u8; 12] = fill(80 + n as u8);
        let sealed = seal_with_nonce(key, binding, nonce, plaintext);
        assert_eq!(
            envelope::open([*key], binding, &sealed).unwrap(),
            *plaintext
        );
        seal.push(json!({
            "name": name,
            "key": kname(key),
            "nonce": hex(&nonce),
            "binding": binding_json(binding),
            "plaintext": hex(plaintext),
            "aad": hex(&envelope::aad(&sealed, binding)),
            "envelope": hex(&sealed),
        }));
    }

    // Negatives, from the row and field envelopes.
    let row_env = seal_with_nonce(&ck, &row, fill(80), b"loro\x00an update");
    let cp_env = seal_with_nonce(&ck, &checkpoint, fill(81), &checkpoint_plain);
    let field_env = unhex(seal[3]["envelope"].as_str().unwrap());
    let edit = |bytes: &[u8], at: usize, value: u8| {
        let mut out = bytes.to_vec();
        out[at] = value;
        out
    };
    let row_with = |chat_id, room, batch_id, device| Binding::Row {
        chat_id,
        room,
        batch_id,
        device,
    };
    let mut open_cases: Vec<(&str, Binding, Vec<u8>, Vec<&ContentKey>)> = vec![
        (
            "wrong key under the same id",
            row,
            row_env.clone(),
            vec![&impostor],
        ),
        ("unknown key id", row, row_env.clone(), vec![&other, &wk]),
        (
            "tampered AAD: chat id",
            row_with("chat-other", ROOM, "b-01HZX3", "ios-3fa94c21"),
            row_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: room",
            row_with("chat-7c1e", "chat2", "b-01HZX3", "ios-3fa94c21"),
            row_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: batch id",
            row_with("chat-7c1e", ROOM, "b-other", "ios-3fa94c21"),
            row_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: device",
            row_with("chat-7c1e", ROOM, "b-01HZX3", "device-a"),
            row_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: seq covered",
            Binding::Checkpoint {
                chat_id: "chat-7c1e",
                room: ROOM,
                seq_covered: 413,
            },
            cp_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: row kind",
            Binding::Field {
                row_kind: "sessions",
                row_id: "chat-7c1e",
                field_name: "title",
            },
            field_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: row id",
            Binding::Field {
                row_kind: "chats",
                row_id: "chat-other",
                field_name: "title",
            },
            field_env.clone(),
            vec![&ck],
        ),
        (
            "tampered AAD: field name",
            Binding::Field {
                row_kind: "chats",
                row_id: "chat-7c1e",
                field_name: "lastMessagePreview",
            },
            field_env.clone(),
            vec![&ck],
        ),
        (
            "a checkpoint read as a frontier",
            frontier_b,
            cp_env.clone(),
            vec![&ck],
        ),
        (
            "tampered header: kind",
            row,
            edit(&row_env, 5, 2),
            vec![&ck],
        ),
        (
            "tampered header: key id",
            row,
            edit(&row_env, 8, row_env[8] ^ 1),
            vec![&ck],
        ),
        (
            "tampered header: nonce",
            row,
            edit(&row_env, 20, row_env[20] ^ 1),
            vec![&ck],
        ),
        (
            "tampered header: flags",
            row,
            edit(&row_env, 7, 1),
            vec![&ck],
        ),
        (
            "tampered ciphertext",
            row,
            edit(&row_env, 30, row_env[30] ^ 1),
            vec![&ck],
        ),
        (
            "tampered tag",
            row,
            edit(&row_env, row_env.len() - 1, row_env[row_env.len() - 1] ^ 1),
            vec![&ck],
        ),
        (
            "truncated below the minimum",
            row,
            row_env[..43].to_vec(),
            vec![&ck],
        ),
        (
            "truncated inside the header",
            row,
            row_env[..20].to_vec(),
            vec![&ck],
        ),
        (
            "truncated ciphertext",
            row,
            row_env[..row_env.len() - 1].to_vec(),
            vec![&ck],
        ),
        ("unknown version 02", row, edit(&row_env, 4, 2), vec![&ck]),
        ("unknown algorithm 02", row, edit(&row_env, 6, 2), vec![&ck]),
        ("unknown kind 08", row, edit(&row_env, 5, 8), vec![&ck]),
        (
            "reserved kind 07 in a row context",
            row,
            edit(&row_env, 5, 7),
            vec![&ck],
        ),
        (
            "a plaintext Loro update",
            row,
            unhex(
                "6c6f726f0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            ),
            vec![&ck],
        ),
        ("empty", row, Vec::new(), vec![&ck]),
    ];
    // A ciphertext sealed under another key of the same row opens with it.
    open_cases.push((
        "the right key among several",
        row,
        row_env.clone(),
        vec![&other, &ck],
    ));
    let mut open = Vec::new();
    for (name, binding, bytes, keys) in open_cases {
        let reason = envelope::open(keys.iter().copied(), &binding, &bytes)
            .err()
            .map(Refusal::reason);
        let header = Header::check(&bytes, binding.kind())
            .err()
            .map(Refusal::reason);
        open.push(json!({
            "name": name,
            "binding": binding_json(&binding),
            "envelope": hex(&bytes),
            "keys": keys.iter().map(|k| kname(k)).collect::<Vec<_>>(),
            "reason": reason,
            "headerReason": header,
        }));
    }

    // Key wraps.
    let ak = AccountKey::from_bytes(2, fill(202));
    let wrap = wrap_key_with_nonce(&ak, "chats", "chat-7c1e", &ck, fill(90));
    let wrap_bad: Vec<(&str, &str, &str, [u8; 8], u32)> = vec![
        ("another row", "chats", "chat-other", ck.id(), 2),
        ("another kind", "bots", "chat-7c1e", ck.id(), 2),
        ("another key id", "chats", "chat-7c1e", wk.id(), 2),
        (
            "another account key version",
            "chats",
            "chat-7c1e",
            ck.id(),
            3,
        ),
    ];
    let wraps = json!({
        "ak": {"version": 2, "key": hex(&fill::<32>(202))},
        "ok": {
            "rowKind": "chats", "rowId": "chat-7c1e", "keyId": hex(&ck.id()), "key": hex(&*ck.secret()),
            "nonce": hex(&fill::<12>(90)), "wrap": b64(&wrap),
            "aad": hex(&[b"cypher-e2e-ck-v1\0".as_slice(), &lp(b"chats"), &lp(b"chat-7c1e"), &ck.id(), &2u32.to_be_bytes()].concat()),
        },
        "refused": wrap_bad.iter().map(|(name, kind, id, key_id, version)| {
            let ak = AccountKey::from_bytes(*version, fill(202));
            let reason = unwrap_key(&ak, kind, id, *key_id, &wrap).err().map(Refusal::reason);
            json!({"name": name, "rowKind": kind, "rowId": id, "keyId": hex(key_id), "akVersion": version, "reason": reason})
        }).collect::<Vec<_>>(),
        "rowField": {
            "v": 1, "state": "on", "since": AT,
            "keys": [RowKey { id: ck.id(), ak: 2, wrap }],
        },
    });
    assert_eq!(
        unwrap_key(&ak, "chats", "chat-7c1e", ck.id(), &wrap).unwrap(),
        ck
    );

    // Checkpoint / frontier pairing.
    let other_id: [u8; CHECKPOINT_ID_LEN] = fill(71);
    let c = parse_checkpoint(&checkpoint_plain).unwrap();
    let pairs = [
        ("same checkpoint", frontier_plain.clone()),
        (
            "another checkpoint id",
            frontier_plaintext(&other_id, &frontier),
        ),
        (
            "another frontier",
            frontier_plaintext(&checkpoint_id, &unhex("0100c0ffee0400000000000000")),
        ),
    ];
    let pairing = json!({
        "checkpointId": hex(&checkpoint_id),
        "frontier": hex(&frontier),
        "snapshot": hex(&snapshot),
        "checkpointPlaintext": hex(&checkpoint_plain),
        "frontierPlaintext": hex(&frontier_plain),
        "pairs": pairs.iter().map(|(name, f)| {
            let result = same_checkpoint(&c, &parse_frontier(f).unwrap()).err().map(Refusal::reason);
            json!({"name": name, "frontierPlaintext": hex(f), "reason": result})
        }).collect::<Vec<_>>(),
        "malformed": [hex(&checkpoint_plain[..19]), hex(&{
            let mut long = checkpoint_plain.clone();
            long[16..20].copy_from_slice(&1000u32.to_be_bytes());
            long
        })],
    });

    // Registry fields.
    let seal_cases = vec![
        (
            "a chat row",
            "chats",
            "chat-7c1e",
            &ck,
            json!({
                "archived": false,
                "child": {"agent": "scout", "mode": "sync", "parentChatId": "chat-1", "parentRunId": "run-9",
                          "profile": {"model": "opus", "systemPrompt": "Be brief.", "tools": ["read"]},
                          "task": "Find the flaky test", "toolCallId": "tc-1"},
                "deviceId": "device-a",
                "id": "chat-7c1e",
                "lastMessagePreview": null,
                "title": "Fix the 登录 bug",
            }),
        ),
        (
            "a sessions row with permission ask",
            "sessions",
            "chat-7c1e",
            &ck,
            json!({
                "asking": {
                    "askedAt": 9,
                    "askedBy": "scout",
                    "fromChatId": "chat-sub-1",
                    "goal": {"goalId": "g2", "objective": "Deploy prod", "reason": "Blocked on approval"},
                    "permission": "escalate",
                    "requestId": "req-42",
                    "tone": "warning",
                },
                "chatId": "chat-7c1e",
                "status": "awaitingInput",
            }),
        ),
        (
            "a sessions row",
            "sessions",
            "chat-7c1e",
            &ck,
            json!({
                "asking": {"askedAt": 5, "goal": {"goalId": "g1", "objective": "Ship it"}, "requestId": "goal:g1"},
                "chatId": "chat-7c1e",
                "notice": {"text": "Compacted"},
                "progress": null,
                "status": "asking",
                "subagents": [{"agent": "scout", "mode": "async", "progress": "reading", "runId": "r1",
                               "startedAt": 1, "status": "running", "task": "Read the logs", "updatedAt": 2}],
            }),
        ),
        (
            "a workspace row",
            "bots",
            "bot-1",
            &wk,
            json!({
                "chatId": "chat-w", "hostDeviceId": "device-a", "id": "bot-1",
                "instructions": "Keep the release notes short.", "name": "Release desk",
            }),
        ),
        (
            "a plan record",
            "botWork",
            "work-1",
            &wk,
            json!({
                "botId": "bot-1", "chatId": "chat-w", "createdAt": 3, "decision": {"approve": true, "at": 4},
                "id": "work-1", "instruction": "Ship 0.4.11", "state": "running",
                "steps": [{"id": "s1", "title": "Tag"}], "title": "Release 0.4.11",
            }),
        ),
        (
            "a memory store row",
            "memoryStores",
            "mem-you",
            &other,
            json!({
                "decided": [{"at": 1, "id": "h0", "saved": true}],
                "held": [{"at": 1, "chatId": "c", "id": "h1", "path": "/you/MEMORY.md", "reason": "personal"}],
                "id": "mem-you",
                "lastPass": {"at": 1, "changes": 2, "id": "p1", "manual": false, "outcome": "done", "sources": 3,
                             "summary": "Learned the owner likes tea", "tokens": 9},
                "preview": "# The user\n- Likes tea",
            }),
        ),
        (
            "a kind with nothing sealed",
            "devices",
            "device-a",
            &ck,
            json!({"id": "device-a", "name": "Studio Mac"}),
        ),
    ];
    let mut registry_seal = Vec::new();
    let mut sealed_rows = Vec::new();
    for (name, kind, row_id, key, fields) in &seal_cases {
        let input = canonical(fields.clone());
        let sealed =
            fields::seal_fields_with(kind, row_id, input.as_object().unwrap(), key, &mut |f| {
                nonce_for(f)
            });
        let back =
            fields::unseal_fields(kind, row_id, &sealed, &Map::new(), &[(*key).clone()], true);
        assert_eq!(Value::Object(back.fields.clone()), input, "{name}");
        assert!(back.reseal.is_empty() && back.failed.is_empty(), "{name}");
        let stand_ins: Map<String, Value> = sealed
            .iter()
            .filter(|(k, _)| !k.ends_with("Sealed"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let sealed_names: Vec<&String> = sealed
            .iter()
            .filter(|(k, v)| k.ends_with("Sealed") && v.is_string())
            .map(|(k, _)| k)
            .collect();
        registry_seal.push(json!({
            "name": name, "kind": kind, "rowId": row_id, "key": kname(key),
            "fields": input, "standIns": stand_ins, "sealed": sealed_names,
            "nonces": sealed_names.iter().map(|n| {
                let field = n.trim_end_matches("Sealed");
                (field.to_string(), Value::String(hex(&nonce_for(field))))
            }).collect::<Map<_, _>>(),
            "row": sealed,
        }));
        sealed_rows.push((kind, row_id, key, sealed));
    }
    // Reading, including the §6.2 legacy-write rule.
    let (_, _, _, chat_row) = &sealed_rows[0];
    let (_, _, _, permission_session_row) = &sealed_rows[1];
    let older = "1764400000000-000000-device-a";
    let newer = "1764400000001-000000-device-b";
    let read_case = |name: &str,
                     kind: &str,
                     row_id: &str,
                     row: Map<String, Value>,
                     clocks: Value,
                     keys: Vec<&ContentKey>,
                     encrypted: bool| {
        let keys: Vec<ContentKey> = keys.into_iter().cloned().collect();
        let out = fields::unseal_fields(
            kind,
            row_id,
            &row,
            clocks.as_object().unwrap(),
            &keys,
            encrypted,
        );
        json!({
            "name": name, "kind": kind, "rowId": row_id, "row": row, "clocks": clocks,
            "keys": keys.iter().map(kname).collect::<Vec<_>>(), "encrypted": encrypted,
            "expect": {
                "fields": out.fields,
                "reseal": out.reseal,
                "failed": out.failed.iter().map(|(f, r)| json!({"field": f, "reason": r.reason()})).collect::<Vec<_>>(),
            },
        })
    };
    let mut renamed = chat_row.clone();
    renamed.insert("title".into(), json!("Renamed on 0.4.10"));
    let mut placeholder = chat_row.clone();
    placeholder.insert("title".into(), json!(fields::CHAT_TITLE));
    let registry_read = vec![
        read_case(
            "the sealed fields open",
            "chats",
            "chat-7c1e",
            chat_row.clone(),
            json!({"title": older, "titleSealed": older}),
            vec![&ck],
            true,
        ),
        read_case(
            "without the key: stand-ins, failures named",
            "chats",
            "chat-7c1e",
            chat_row.clone(),
            json!({}),
            vec![],
            true,
        ),
        read_case(
            "with another key under the same id: failed authentication",
            "chats",
            "chat-7c1e",
            chat_row.clone(),
            json!({}),
            vec![&impostor],
            true,
        ),
        read_case(
            "moved to another row",
            "chats",
            "chat-other",
            chat_row.clone(),
            json!({}),
            vec![&ck],
            true,
        ),
        read_case(
            "a shipped client's newer rename wins and is resealed",
            "chats",
            "chat-7c1e",
            renamed.clone(),
            json!({"title": newer, "titleSealed": older}),
            vec![&ck],
            true,
        ),
        read_case(
            "an older plain value loses to the sealed one",
            "chats",
            "chat-7c1e",
            renamed,
            json!({"title": older, "titleSealed": newer}),
            vec![&ck],
            true,
        ),
        read_case(
            "a newer plain stand-in is not a rename",
            "chats",
            "chat-7c1e",
            placeholder,
            json!({"title": newer, "titleSealed": older}),
            vec![&ck],
            true,
        ),
        read_case(
            "plain text in an encrypted row without a sealed field is resealed",
            "chats",
            "chat-7c1e",
            json!({"id": "chat-7c1e", "title": "Plain title"})
                .as_object()
                .unwrap()
                .clone(),
            json!({}),
            vec![&ck],
            true,
        ),
        read_case(
            "a plaintext row is left alone",
            "chats",
            "chat-9",
            json!({"id": "chat-9", "title": "Plain title"})
                .as_object()
                .unwrap()
                .clone(),
            json!({}),
            vec![],
            false,
        ),
        read_case(
            "a sessions permission ask keeps enums without the key and hides askedBy/goal",
            "sessions",
            "chat-7c1e",
            permission_session_row.clone(),
            json!({}),
            vec![],
            true,
        ),
        read_case(
            "a sessions permission ask unseals askedBy and goal with the key",
            "sessions",
            "chat-7c1e",
            permission_session_row.clone(),
            json!({}),
            vec![&ck],
            true,
        ),
    ];

    let units: Vec<Value> = [0usize, 1, 2, 3, 100, 1000]
        .iter()
        .map(|&n| json!({"plaintextBytes": n, "units": sealed_field_units(n)}))
        .collect();

    json!({
        "about": "End-to-end envelopes, key wraps and sealed registry fields (docs/design/e2e-chats.md §4, §6). Generated by crates/e2e/tests/it/vectors.rs. Byte strings are lowercase hex; wraps and sealed values are base64url without padding.",
        "constants": {
            "magic": hex(&envelope::MAGIC), "version": 1, "algorithm": 1, "headerLen": envelope::HEADER_LEN,
            "overhead": envelope::OVERHEAD, "room": ROOM, "fieldPrefix": envelope::FIELD_PREFIX,
            "aadDomain": "cypher-e2e-v1\u{0}",
            "kinds": {"row": 1, "checkpoint": 2, "frontier": 3, "field": 4, "blob": 5, "attachment": 6, "presence": 7},
        },
        "keys": [key_json("ck", &ck), key_json("wk", &wk), key_json("store", &other), key_json("impostor", &impostor)],
        "seal": seal,
        "open": open,
        "wraps": wraps,
        "checkpoints": pairing,
        "registryFields": {
            "placeholders": {"chatTitle": fields::CHAT_TITLE, "chatPreview": fields::CHAT_PREVIEW, "workspaceName": fields::WORKSPACE_NAME},
            "table": table_json(),
            "seal": registry_seal,
            "read": registry_read,
            "units": units,
        },
    })
}

fn lp(bytes: &[u8]) -> Vec<u8> {
    [(bytes.len() as u32).to_be_bytes().as_slice(), bytes].concat()
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn check_file(name: &str, built: Value) {
    let path = format!(
        "{}/../../protocol/vectors/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let built = serde_json::to_string_pretty(&canonical(built)).unwrap() + "\n";
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        std::fs::write(&path, &built).unwrap();
    }
    let committed = std::fs::read_to_string(&path).expect("run with UPDATE_VECTORS=1 to create it");
    assert!(
        committed == built,
        "{path} is stale; regenerate with UPDATE_VECTORS=1"
    );
}

#[test]
fn key_vectors_match_the_committed_file() {
    check_file("e2e-keys-v1.json", build_keys());
}

#[test]
fn row_vectors_match_the_committed_file() {
    check_file("e2e-rows-v1.json", build_rows());
}

/// The committed row file, read back the way another implementation would.
#[test]
fn the_committed_row_vectors_check_in_rust() {
    let path = format!(
        "{}/../../protocol/vectors/e2e-rows-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let keys: Vec<(String, ContentKey)> = file["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            let key = ContentKey::from_parts(
                unhex(k["id"].as_str().unwrap()).try_into().unwrap(),
                unhex(k["key"].as_str().unwrap()).try_into().unwrap(),
            );
            (k["name"].as_str().unwrap().to_string(), key)
        })
        .collect();
    let key = |name: &Value| {
        &keys
            .iter()
            .find(|(n, _)| n == name.as_str().unwrap())
            .unwrap()
            .1
    };
    for case in file["seal"].as_array().unwrap() {
        let binding = binding_from(&case["binding"]);
        let sealed = seal_with_nonce(
            key(&case["key"]),
            &binding,
            unhex(case["nonce"].as_str().unwrap()).try_into().unwrap(),
            &unhex(case["plaintext"].as_str().unwrap()),
        );
        assert_eq!(hex(&sealed), case["envelope"], "{}", case["name"]);
        assert_eq!(
            Kind::from_byte(sealed[5]).unwrap().name(),
            case["binding"]["kind"]
        );
    }
    for case in file["open"].as_array().unwrap() {
        let binding = binding_from(&case["binding"]);
        let case_keys: Vec<&ContentKey> =
            case["keys"].as_array().unwrap().iter().map(key).collect();
        let bytes = unhex(case["envelope"].as_str().unwrap());
        let reason = envelope::open(case_keys, &binding, &bytes)
            .err()
            .map(Refusal::reason);
        assert_eq!(json!(reason), case["reason"], "{}", case["name"]);
        let header = Header::check(&bytes, binding.kind())
            .err()
            .map(Refusal::reason);
        assert_eq!(json!(header), case["headerReason"], "{}", case["name"]);
    }
    for case in file["registryFields"]["read"].as_array().unwrap() {
        let case_keys: Vec<ContentKey> = case["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| key(k).clone())
            .collect();
        let out = fields::unseal_fields(
            case["kind"].as_str().unwrap(),
            case["rowId"].as_str().unwrap(),
            case["row"].as_object().unwrap(),
            case["clocks"].as_object().unwrap(),
            &case_keys,
            case["encrypted"].as_bool().unwrap(),
        );
        assert_eq!(
            canonical(Value::Object(out.fields)),
            case["expect"]["fields"],
            "{}",
            case["name"]
        );
        assert_eq!(
            json!(out.reseal),
            case["expect"]["reseal"],
            "{}",
            case["name"]
        );
    }
    assert_eq!(table_json(), file["registryFields"]["table"]);
}

/// The committed key file: records, envelopes and refusals against its
/// chain.
#[test]
fn the_committed_key_vectors_check_in_rust() {
    let path = format!(
        "{}/../../protocol/vectors/e2e-keys-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let entries: Vec<TrustEntry> =
        serde_json::from_value(file["chain"]["entries"].clone()).unwrap();
    let chain = ChainState::new(&TrustChain::verify(entries).unwrap());
    let records: Vec<AkRecord> = file["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| serde_json::from_value(r["record"].clone()).unwrap())
        .collect();
    let records = AkRecords::verify(&chain, records).unwrap();
    let secret = |opener: &str| -> [u8; 32] {
        if opener == RECOVERY {
            unhex(file["recovery"]["derivation"]["secret"].as_str().unwrap())
                .try_into()
                .unwrap()
        } else {
            let device = file["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["id"] == opener)
                .unwrap();
            unhex(device["dhSecret"].as_str().unwrap())
                .try_into()
                .unwrap()
        }
    };
    for case in file["envelopes"].as_array().unwrap() {
        let envelope: KeyEnvelope = serde_json::from_value(case["envelope"].clone()).unwrap();
        let record = records.get(envelope.version).unwrap();
        envelope.verify(&chain, record).unwrap();
        let key = envelope
            .open(&secret(case["opener"].as_str().unwrap()), record)
            .unwrap();
        assert_eq!(hex(&*key.secret()), case["key"]);
    }
    let recovery: RecoveryRecord =
        serde_json::from_value(file["recovery"]["record"]["record"].clone()).unwrap();
    recovery.verify(&chain).unwrap();
    for case in file["policy"]["readiness"].as_array().unwrap() {
        let input: ReadinessInput = serde_json::from_value(case["input"].clone()).unwrap();
        assert_eq!(
            to_json(&policy::readiness(&input)),
            case["expect"],
            "{}",
            case["name"]
        );
    }
}
