// Standalone Foundation runner: tests the iOS end-to-end sources
// (apps/ios/Cypher/Sync/E2E*.swift, DeviceTrust.swift and the vendored
// Argon2 C) against protocol/vectors/e2e-keys-v1.json and e2e-rows-v1.json
// without a simulator. The vectors come from the Rust implementation
// (crates/e2e/tests/it/vectors.rs), so this proves the Swift envelopes, wraps,
// HPKE envelopes, recovery derivation, sealed fields and readiness rule match
// it byte for byte. scripts/check.sh's macos-test stage builds and runs it.
import CryptoKit
import Foundation

private func hex(_ value: Any?) -> Data {
    TrustHex.decode(value as! String)!
}

private func decode<T: Decodable>(_ type: T.Type, _ value: Any) -> T {
    let data = try! JSONSerialization.data(withJSONObject: value)
    return try! JSONDecoder().decode(type, from: data)
}

private func expect(_ condition: @autoclosure () throws -> Bool, _ message: @autoclosure () -> String = "") throws {
    let ok = try condition()
    precondition(ok, message())
}

private func refusal(_ body: () throws -> Void) -> String? {
    do {
        try body()
        return nil
    } catch let refusal as E2ERefusal {
        return refusal.reason
    } catch {
        return "\(error)"
    }
}

private func binding(_ b: [String: Any]) -> E2EBinding {
    let s = { (key: String) in b[key] as! String }
    switch s("kind") {
    case "row": return .row(chatId: s("chatId"), room: s("room"), batchId: s("batchId"), device: s("device"))
    case "checkpoint":
        return .checkpoint(chatId: s("chatId"), room: s("room"), seqCovered: (b["seqCovered"] as! NSNumber).uint64Value)
    case "frontier":
        return .frontier(chatId: s("chatId"), room: s("room"), seqCovered: (b["seqCovered"] as! NSNumber).uint64Value)
    default: return .field(rowKind: s("rowKind"), rowId: s("rowId"), fieldName: s("fieldName"))
    }
}

private func checkRows(_ file: [String: Any]) throws {
    var keys: [String: E2EContentKey] = [:]
    for k in file["keys"] as! [[String: Any]] {
        keys[k["name"] as! String] = E2EContentKey(id: hex(k["id"]), key: hex(k["key"]))
    }
    for c in file["seal"] as! [[String: Any]] {
        let name = c["name"] as! String
        let b = binding(c["binding"] as! [String: Any])
        let key = keys[c["key"] as! String]!
        let sealed = try E2EEnvelope.seal(hex(c["plaintext"]), key: key, binding: b, nonce: hex(c["nonce"]))
        precondition(sealed == hex(c["envelope"]), "seal \(name)")
        precondition(E2EEnvelope.aad(header: sealed, binding: b) == hex(c["aad"]), "aad \(name)")
        try expect(try E2EEnvelope.open(sealed, keys: [key], binding: b) == hex(c["plaintext"]), "open \(name)")
        // Our own random nonce round-trips.
        let own = try E2EEnvelope.seal(hex(c["plaintext"]), key: key, binding: b)
        try expect(try E2EEnvelope.open(own, keys: [key], binding: b) == hex(c["plaintext"]), "round trip \(name)")
    }
    for c in file["open"] as! [[String: Any]] {
        let name = c["name"] as! String
        let b = binding(c["binding"] as! [String: Any])
        let caseKeys = (c["keys"] as! [String]).map { keys[$0]! }
        let bytes = hex(c["envelope"])
        let got = refusal { _ = try E2EEnvelope.open(bytes, keys: caseKeys, binding: b) }
        precondition(got == c["reason"] as? String, "open \(name): \(got ?? "ok")")
        let header = refusal { _ = try E2EHeader.check(bytes, expected: b.kind) }
        precondition(header == c["headerReason"] as? String, "header \(name): \(header ?? "ok")")
    }

    let wraps = file["wraps"] as! [String: Any]
    let akJSON = wraps["ak"] as! [String: Any]
    let ak = E2EAccountKey(version: (akJSON["version"] as! NSNumber).uint32Value, key: hex(akJSON["key"]))
    let ok = wraps["ok"] as! [String: Any]
    let ck = E2EContentKey(id: hex(ok["keyId"]), key: hex(ok["key"]))
    let wrap = try E2EWrap.wrapKey(
        ck, ak: ak, rowKind: ok["rowKind"] as! String, rowId: ok["rowId"] as! String, nonce: hex(ok["nonce"]))
    precondition(E2EBytes.base64url(wrap) == ok["wrap"] as! String, "wrap")
    precondition(
        E2EWrap.keyAAD(rowKind: "chats", rowId: ok["rowId"] as! String, keyId: ck.id, ak: 2) == hex(ok["aad"]),
        "wrap aad")
    for c in wraps["refused"] as! [[String: Any]] {
        let other = E2EAccountKey(version: (c["akVersion"] as! NSNumber).uint32Value, key: ak.key)
        let got = refusal {
            _ = try E2EWrap.unwrapKey(
                wrap, ak: other, rowKind: c["rowKind"] as! String, rowId: c["rowId"] as! String, keyId: hex(c["keyId"]))
        }
        precondition(got == c["reason"] as? String, "unwrap \(c["name"]!)")
    }
    let rowField = decode(E2ERowE2e.self, wraps["rowField"]!)
    var ring = E2EKeyRing()
    ring.insert(ak)
    let opened = E2ERowE2e.openKeys(rowField.keys, ring: ring, rowKind: "chats", rowId: ok["rowId"] as! String)
    precondition(opened.opened == [ck] && opened.refused.isEmpty, "row field keys")

    let cp = file["checkpoints"] as! [String: Any]
    let plain = E2EEnvelope.checkpointPlaintext(
        id: hex(cp["checkpointId"]), frontier: hex(cp["frontier"]), snapshot: hex(cp["snapshot"]))
    precondition(plain == hex(cp["checkpointPlaintext"]), "checkpoint plaintext")
    precondition(
        E2EEnvelope.frontierPlaintext(id: hex(cp["checkpointId"]), frontier: hex(cp["frontier"]))
            == hex(cp["frontierPlaintext"]), "frontier plaintext")
    for pair in cp["pairs"] as! [[String: Any]] {
        let got = refusal { try E2EEnvelope.sameCheckpoint(plain, frontier: hex(pair["frontierPlaintext"])) }
        precondition(got == pair["reason"] as? String, "pair \(pair["name"]!)")
    }
    for bad in cp["malformed"] as! [String] {
        precondition(refusal { _ = try E2EEnvelope.parseCheckpoint(hex(bad)) } == "malformed", "malformed checkpoint")
    }

    let registry = file["registryFields"] as! [String: Any]
    let table = registry["table"] as! [[String: Any]]
    precondition(table.count == E2EFields.table.count, "table size")
    for (mine, theirs) in zip(E2EFields.table, table) {
        precondition(E2EFields.same(mine.json, theirs), "table row \(mine.kind)")
    }
    for c in registry["seal"] as! [[String: Any]] {
        let name = c["name"] as! String
        let kind = c["kind"] as! String
        let rowId = c["rowId"] as! String
        let key = keys[c["key"] as! String]!
        let nonces = c["nonces"] as! [String: String]
        let sealed = try E2EFields.sealFields(
            kind: kind, rowId: rowId, fields: c["fields"] as! [String: Any], key: key,
            nonce: { nonces[$0].flatMap { TrustHex.decode($0) } })
        let standIns = sealed.filter { !$0.key.hasSuffix("Sealed") }
        precondition(E2EFields.same(standIns, c["standIns"]), "stand-ins \(name)")
        let names = sealed.filter { $0.key.hasSuffix("Sealed") && $0.value is String }.keys.sorted()
        precondition(names == (c["sealed"] as! [String]).sorted(), "sealed names \(name)")
        for row in [sealed, c["row"] as! [String: Any]] {
            let read = E2EFields.unsealFields(
                kind: kind, rowId: rowId, fields: row, clocks: [:], keys: [key], encrypted: true)
            precondition(E2EFields.same(read.fields, c["fields"]), "unseal \(name)")
            precondition(read.reseal.isEmpty && read.failed.isEmpty, "unseal clean \(name)")
        }
    }
    for c in registry["read"] as! [[String: Any]] {
        let name = c["name"] as! String
        let read = E2EFields.unsealFields(
            kind: c["kind"] as! String, rowId: c["rowId"] as! String, fields: c["row"] as! [String: Any],
            clocks: c["clocks"] as! [String: Any], keys: (c["keys"] as! [String]).map { keys[$0]! },
            encrypted: c["encrypted"] as! Bool)
        let expected = c["expect"] as! [String: Any]
        precondition(E2EFields.same(read.fields, expected["fields"]), "read fields \(name)")
        precondition(read.reseal == expected["reseal"] as! [String], "read reseal \(name)")
        let failed = read.failed.map { ["field": $0.field, "reason": $0.refusal.reason] }
        precondition(E2EFields.same(failed, expected["failed"]), "read failed \(name)")
    }
    for c in registry["units"] as! [[String: Any]] {
        let n = (c["plaintextBytes"] as! NSNumber).intValue
        precondition(E2EEnvelope.sealedFieldUnits(n) == (c["units"] as! NSNumber).intValue, "units \(n)")
    }
}

private func checkKeys(_ file: [String: Any]) throws {
    let entries = decode([TrustEntry].self, (file["chain"] as! [String: Any])["entries"]!)
    let chain = try E2EChainState(entries: entries)
    var secrets: [String: Curve25519.KeyAgreement.PrivateKey] = [:]
    var signers: [String: Curve25519.Signing.PrivateKey] = [:]
    for d in file["devices"] as! [[String: Any]] {
        secrets[d["id"] as! String] = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: hex(d["dhSecret"]))
        signers[d["id"] as! String] = try Curve25519.Signing.PrivateKey(rawRepresentation: hex(d["signSecret"]))
    }
    let recoveryFile = file["recovery"] as! [String: Any]
    let derivation = recoveryFile["derivation"] as! [String: Any]
    secrets[E2EKeyEnvelope.recovery] = try Curve25519.KeyAgreement.PrivateKey(
        rawRepresentation: hex(derivation["secret"]))

    for k in file["accountKeys"] as! [[String: Any]] {
        let ak = E2EAccountKey(version: (k["version"] as! NSNumber).uint32Value, key: hex(k["key"]))
        precondition(ak.commit == hex(k["commit"]), "commit v\(ak.version)")
    }
    var recordList: [E2EAkRecord] = []
    for c in file["records"] as! [[String: Any]] {
        let record = decode(E2EAkRecord.self, c["record"]!)
        try expect(try record.signingBytes == hex(c["signingBytes"]), "record signing bytes v\(record.version)")
        recordList.append(record)
    }
    let records = try E2EAkRecords(recordList, chain: chain)
    let keys = (file["accountKeys"] as! [[String: Any]]).map {
        E2EAccountKey(version: ($0["version"] as! NSNumber).uint32Value, key: hex($0["key"]))
    }
    // The ring wrap in v2's record, rebuilt from its nonce.
    let v2 = (file["records"] as! [[String: Any]])[1]
    let prev = try E2EWrap.wrapRing(newer: keys[1], older: keys[0], nonce: hex(v2["ringNonce"]))
    precondition(E2EBytes.base64url(prev) == records.records[2]!.prev, "ring wrap")

    var envelopes: [E2EKeyEnvelope] = []
    for c in file["envelopes"] as! [[String: Any]] {
        let envelope = decode(E2EKeyEnvelope.self, c["envelope"]!)
        try expect(try envelope.signingBytes == hex(c["signingBytes"]), "envelope signing bytes")
        precondition(
            E2EHPKE.info(version: envelope.version, to: envelope.to, toKey: hex(envelope.toKey)) == hex(c["info"]),
            "info")
        let record = records.records[envelope.version]!
        try envelope.verify(chain, record: record)
        let opener = c["opener"] as! String
        let key = try envelope.open(secret: secrets[opener]!, record: record)
        precondition(key.key == hex(c["key"]), "envelope key \(envelope.to) v\(envelope.version)")
        envelopes.append(envelope)
    }
    for c in file["unlock"] as! [[String: Any]] {
        let opener = c["opener"] as! String
        let ring = try E2EKeyRing.unlock(
            to: opener, secret: secrets[opener]!, chain: chain, records: records, envelopes: envelopes)
        let versions = (c["ring"] as! [[String: Any]]).map { ($0["version"] as! NSNumber).uint32Value }
        precondition(ring.keys.keys.sorted(by: >) == versions, "unlock \(c["name"]!)")
        for k in c["ring"] as! [[String: Any]] {
            precondition(ring.keys[(k["version"] as! NSNumber).uint32Value]!.key == hex(k["key"]), "ring key")
        }
        try expect(try E2EKeyRing(stored: ring.stored) == ring, "ring storage")
    }
    precondition(
        refusal {
            _ = try E2EKeyRing.unlock(
                to: "device-x", secret: secrets["device-x"]!, chain: chain, records: records, envelopes: envelopes)
        } == "no_envelope", "outsider")
    // The phone seals its own envelope (random ephemeral); the receiver opens it.
    let phone = "ios-3fa94c21"
    let mine = try E2EKeyEnvelope.seal(
        keys[1], to: "device-a", toKey: secrets["device-a"]!.publicKey.rawRepresentation, writerId: phone,
        sign: signers[phone]!, at: 1)
    try mine.verify(chain, record: records.records[2]!)
    try expect(try mine.open(secret: secrets["device-a"]!, record: records.records[2]!) == keys[1], "own envelope")

    let handover = file["handover"] as! [String: Any]
    let before = try E2EChainState(entries: Array(entries.prefix((handover["chainLength"] as! NSNumber).intValue)))
    precondition(
        e2eEnvelopesDue(chain: before, version: 1, envelopes: []).map(\.id) == handover["due"] as! [String], "handover")
    precondition(records.rotationDue(chain) == false, "rotation after v2")
    let onlyV1 = try E2EAkRecords([records.records[1]!], chain: chain)
    precondition(onlyV1.rotationDue(chain), "rotation due after the removal")

    // HPKE, RFC 9180 A.2.1.
    let rfc = file["hpkeRfc9180"] as! [String: Any]
    let sk = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: hex(rfc["skRm"]))
    precondition(sk.publicKey.rawRepresentation == hex(rfc["pkRm"]), "rfc pk")
    let pt = try E2EHPKE.open(
        hex(rfc["ct"]), secret: sk, enc: hex(rfc["enc"]), info: hex(rfc["info"]), aad: hex(rfc["aad"]))
    precondition(pt == hex(rfc["pt"]), "rfc 9180")

    // Recovery.
    let rfc9106 = recoveryFile["rfc9106"] as! [String: Any]
    let tag = try E2ERecovery.argon2id(
        password: hex(rfc9106["password"]), salt: hex(rfc9106["salt"]), secret: hex(rfc9106["secret"]),
        associatedData: hex(rfc9106["ad"]), memoryKiB: (rfc9106["m"] as! NSNumber).uint32Value,
        passes: (rfc9106["t"] as! NSNumber).uint32Value, lanes: (rfc9106["p"] as! NSNumber).uint32Value)
    precondition(tag == hex(rfc9106["tag"]), "rfc 9106")
    for c in recoveryFile["passphrases"] as! [[String: Any]] {
        let input = c["input"] as! String
        precondition(E2ERecovery.normalize(input) == c["normalized"] as! String, "normalize \(c["name"]!)")
        precondition(((try? E2ERecovery.validate(input)) != nil) == c["valid"] as! Bool, "valid \(c["name"]!)")
    }
    let kdf = decode(E2EKdfParams.self, derivation["kdf"]!)
    let seed = try E2ERecovery.seed(derivation["passphrase"] as! String, kdf: kdf)
    precondition(seed == hex(derivation["seed"]), "seed")
    let recoveryKey = try E2ERecovery.key(seed: seed)
    precondition(recoveryKey.rawRepresentation == hex(derivation["secret"]), "recovery secret")
    precondition(recoveryKey.publicKey.rawRepresentation == hex(derivation["public"]), "recovery public")
    let recordFile = recoveryFile["record"] as! [String: Any]
    let recovery = decode(E2ERecoveryRecord.self, recordFile["record"]!)
    try expect(try recovery.signingBytes == hex(recordFile["signingBytes"]), "recovery signing bytes")
    try recovery.verify(chain)
    try expect(
        try recovery.unlock(derivation["passphrase"] as! String).rawRepresentation == recoveryKey.rawRepresentation)

    // Policy.
    let policy = file["policy"] as! [String: Any]
    for c in policy["records"] as! [[String: Any]] {
        let record = decode(E2EPolicyRecord.self, c["record"]!)
        precondition(record.signingBytes == hex(c["signingBytes"]), "policy signing bytes")
        try record.verify(chain)
    }
    for c in policy["readiness"] as! [[String: Any]] {
        let got = E2EReadiness.of(decode(E2EReadinessInput.self, c["input"]!))
        precondition(got == decode(E2EReadiness.self, c["expect"]!), "readiness \(c["name"]!): \(got)")
    }

    // Refusals.
    for c in file["refusals"] as! [[String: Any]] {
        let name = c["name"] as! String
        let item = c["item"]!
        let got: String?
        switch c["check"] as! String {
        case "record": got = refusal { try decode(E2EAkRecord.self, item).verify(chain) }
        case "envelope":
            let envelope = decode(E2EKeyEnvelope.self, item)
            got = refusal { try envelope.verify(chain, record: records.records[envelope.version]!) }
        case "open":
            let envelope = decode(E2EKeyEnvelope.self, item)
            got = refusal {
                _ = try envelope.open(
                    secret: secrets[c["opener"] as! String]!, record: records.records[envelope.version]!)
            }
        case "recovery": got = refusal { try decode(E2ERecoveryRecord.self, item).verify(chain) }
        case "policy": got = refusal { try decode(E2EPolicyRecord.self, item).verify(chain) }
        default: got = refusal { _ = try decode(E2ERecoveryRecord.self, item).unlock(c["passphrase"] as! String) }
        }
        precondition(got == c["reason"] as? String, "refusal \(name): \(got ?? "ok")")
    }
}

@main
struct E2EVectors {
    static func main() throws {
        let load = { (path: String) in
            try JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: path))) as! [String: Any]
        }
        try checkKeys(try load(CommandLine.arguments[1]))
        try checkRows(try load(CommandLine.arguments[2]))
        print("e2e vectors: ok")
    }
}
