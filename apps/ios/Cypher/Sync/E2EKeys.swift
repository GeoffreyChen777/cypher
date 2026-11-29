// End-to-end keys: the iOS port of crates/e2e/src/keys.rs and wrap.rs — the
// account key (AK) and its signed records, the ring, HPKE envelopes sealed
// to a member's X25519 chain key (CryptoKit HPKE,
// DHKEM(X25519, HKDF-SHA256) / HKDF-SHA256 / ChaCha20-Poly1305), verification
// against the trust chain, chat/workspace/store key wraps and the rows'
// `e2e` field (docs/design/e2e-chats.md §3, §4.5). The Rust, TypeScript and
// Swift implementations all run protocol/vectors/e2e-keys-v1.json
// (protocol/README.md).
//
// The phone holds the ring and opens envelopes; like any full-control member
// it may also write envelopes for members it verifies (§3.5).

import CryptoKit
import Foundation

/// One AK version.
struct E2EAccountKey: Equatable {
    let version: UInt32
    let key: Data

    init(version: UInt32, key: Data) {
        precondition(key.count == 32)
        self.version = version
        self.key = Data(key)
    }

    /// `SHA-256("cypher-e2e-ak-commit-v1\0" ‖ u32be(version) ‖ AK)`.
    var commit: Data {
        Data(SHA256.hash(data: Data("cypher-e2e-ak-commit-v1\u{0}".utf8) + E2EBytes.u32(version) + key))
    }
}

/// The trust chain replayed position by position: who was a full-control
/// member after each prefix, and where devices were removed.
struct E2EChainState {
    private(set) var chain = TrustChain()
    /// `positions[l]`: members after the first `l` entries, with whether each
    /// is receive-only.
    private var positions: [[String: (device: TrustDevicePublic, receiveOnly: Bool)]] = [[:]]
    private var removes: [UInt64] = []

    init(entries: [TrustEntry]) throws {
        for entry in entries {
            if entry.kind == "remove" { removes.append(entry.seq) }
            try chain.apply(entry)
            let current = chain
            positions.append(
                current.members.mapValues { (device: $0, receiveOnly: current.receiveOnly.contains($0.id)) })
        }
    }

    var length: UInt64 { UInt64(chain.entries.count) }

    func fullControl(at position: UInt64, _ device: String) -> TrustDevicePublic? {
        guard position < positions.count, let member = positions[Int(position)][device], !member.receiveOnly else {
            return nil
        }
        return member.device
    }

    /// Whether a member was removed at or after `position` (§3.6).
    func removed(since position: UInt64) -> Bool {
        removes.contains { $0 >= position }
    }

    private static func verify(_ device: TrustDevicePublic, _ bytes: Data, _ sig: String) -> Bool {
        guard let pub = TrustHex.decode(device.signPub), let sig = TrustHex.decode(sig),
            let key = try? Curve25519.Signing.PublicKey(rawRepresentation: pub)
        else { return false }
        return key.isValidSignature(sig, for: bytes)
    }

    /// A signature by `by` as a full-control member at some position in
    /// `from...to` (clamped to the chain).
    func verifySigner(from: UInt64, to: UInt64? = nil, by: String, bytes: Data, sig: String) throws {
        guard from <= length else { throw E2ERefusal.chainBehind }
        var refusal = E2ERefusal.signerNotMember
        var tried: Set<String> = []
        for position in from...min(to ?? length, length) {
            guard let member = positions[Int(position)][by] else { continue }
            if member.receiveOnly {
                if refusal == .signerNotMember { refusal = .signerReceiveOnly }
                continue
            }
            guard tried.insert(member.device.signPub).inserted else { continue }
            if Self.verify(member.device, bytes, sig) { return }
            refusal = .badSignature
        }
        throw refusal
    }
}

private func signE2E(_ key: Curve25519.Signing.PrivateKey, _ bytes: Data) throws -> String {
    TrustHex.encode(try key.signature(for: bytes))
}

private func hexData(_ text: String, _ count: Int) throws -> Data {
    guard text.utf8.count == count * 2, text.lowercased() == text, let data = TrustHex.decode(text) else {
        throw E2ERefusal.malformed
    }
    return data
}

// MARK: Key wraps (§4.5)

enum E2EWrap {
    static let length = 60

    private static func seal(_ key: Data, nonce: Data, plaintext: Data, aad: Data) throws -> Data {
        let box = try ChaChaPoly.seal(
            plaintext, using: SymmetricKey(data: key), nonce: ChaChaPoly.Nonce(data: nonce), authenticating: aad)
        return nonce + box.ciphertext + box.tag
    }

    private static func open(_ key: Data, wrap: Data, aad: Data) throws -> Data {
        let wrap = [UInt8](wrap)
        guard wrap.count == length else { throw E2ERefusal.malformed }
        do {
            let box = try ChaChaPoly.SealedBox(
                nonce: ChaChaPoly.Nonce(data: Data(wrap[0..<12])), ciphertext: Data(wrap[12..<44]),
                tag: Data(wrap[44..<60]))
            return try ChaChaPoly.open(box, using: SymmetricKey(data: key), authenticating: aad)
        } catch {
            throw E2ERefusal.failedAuthentication
        }
    }

    /// `"cypher-e2e-ck-v1\0" ‖ lp(rowKind) ‖ lp(rowId) ‖ keyId ‖ u32be(ak)`.
    static func keyAAD(rowKind: String, rowId: String, keyId: Data, ak: UInt32) -> Data {
        Data("cypher-e2e-ck-v1\u{0}".utf8) + E2EBytes.lp(rowKind) + E2EBytes.lp(rowId) + keyId + E2EBytes.u32(ak)
    }

    static func wrapKey(_ key: E2EContentKey, ak: E2EAccountKey, rowKind: String, rowId: String, nonce: Data? = nil)
        throws -> Data
    {
        try seal(
            ak.key, nonce: nonce ?? E2EBytes.random(12), plaintext: key.key,
            aad: keyAAD(rowKind: rowKind, rowId: rowId, keyId: key.id, ak: ak.version))
    }

    static func unwrapKey(_ wrap: Data, ak: E2EAccountKey, rowKind: String, rowId: String, keyId: Data) throws
        -> E2EContentKey
    {
        let key = try open(
            ak.key, wrap: wrap, aad: keyAAD(rowKind: rowKind, rowId: rowId, keyId: keyId, ak: ak.version))
        return E2EContentKey(id: keyId, key: key)
    }

    /// AK v(n−1) wrapped under AK v(n): aad `"cypher-e2e-ring-v1\0" ‖ u32be(n)`.
    static func wrapRing(newer: E2EAccountKey, older: E2EAccountKey, nonce: Data? = nil) throws -> Data {
        try seal(
            newer.key, nonce: nonce ?? E2EBytes.random(12), plaintext: older.key,
            aad: Data("cypher-e2e-ring-v1\u{0}".utf8) + E2EBytes.u32(newer.version))
    }

    static func unwrapRing(newer: E2EAccountKey, wrap: Data) throws -> E2EAccountKey {
        guard newer.version > 1 else { throw E2ERefusal.malformed }
        let older = try open(
            newer.key, wrap: wrap, aad: Data("cypher-e2e-ring-v1\u{0}".utf8) + E2EBytes.u32(newer.version))
        return E2EAccountKey(version: newer.version - 1, key: older)
    }
}

/// One key of a row (`e2e.keys[]`).
struct E2ERowKey: Codable, Hashable, Sendable {
    let id: String
    let ak: UInt32
    let wrap: String
}

/// The `e2e` field of a `chats`, `bots` or `memoryStores` row (§3.4).
struct E2ERowE2e: Codable, Hashable, Sendable {
    static let on = "on"
    static let converting = "converting"

    let v: Int
    let state: String
    let keys: [E2ERowKey]
    let since: UInt64?

    /// Switched: content lives in `e2e1` and the row's text is sealed.
    var isOn: Bool { state == Self.on }

    /// A new row key under `ak`: the field of a new encrypted row this
    /// device creates (`RowE2e::mint`).
    static func mint(_ ak: E2EAccountKey, rowKind: String, rowId: String, since: UInt64?) throws
        -> (field: E2ERowE2e, key: E2EContentKey)
    {
        let key = E2EContentKey.generate()
        let wrap = try E2EWrap.wrapKey(key, ak: ak, rowKind: rowKind, rowId: rowId)
        let field = E2ERowE2e(
            v: 1, state: on,
            keys: [E2ERowKey(id: TrustHex.encode(key.id), ak: ak.version, wrap: E2EBytes.base64url(wrap))],
            since: since)
        return (field, key)
    }

    /// `seen` followed by the row's keys it hasn't seen, in order; the last
    /// one is the key to write with.
    static func union(_ seen: [E2ERowKey], _ row: [E2ERowKey]) -> [E2ERowKey] {
        seen + row.filter { key in !seen.contains { $0.id == key.id } }
    }

    /// Every key the ring opens, and the ids it couldn't.
    static func openKeys(_ keys: [E2ERowKey], ring: E2EKeyRing, rowKind: String, rowId: String)
        -> (opened: [E2EContentKey], refused: [(id: String, refusal: E2ERefusal)])
    {
        var opened: [E2EContentKey] = []
        var refused: [(id: String, refusal: E2ERefusal)] = []
        for key in keys {
            guard let ak = ring.keys[key.ak] else {
                refused.append((key.id, .unknownAccountKey))
                continue
            }
            do {
                guard let id = TrustHex.decode(key.id), id.count == 8, let wrap = E2EBytes.fromBase64url(key.wrap)
                else { throw E2ERefusal.malformed }
                opened.append(try E2EWrap.unwrapKey(wrap, ak: ak, rowKind: rowKind, rowId: rowId, keyId: id))
            } catch let refusal as E2ERefusal {
                refused.append((key.id, refusal))
            } catch {
                refused.append((key.id, .malformed))
            }
        }
        return (opened, refused)
    }
}

// MARK: AK records (§3.2)

struct E2EAkRecord: Codable, Equatable {
    let v: Int
    let version: UInt32
    let commit: String
    let chainSeq: UInt64
    /// AK v(version−1) wrapped under this version; absent for version 1.
    let prev: String?
    let by: String
    let at: UInt64
    let sig: String

    var signingBytes: Data {
        get throws {
            var prevBytes = Data()
            if let prev {
                guard let bytes = E2EBytes.fromBase64url(prev), bytes.count == E2EWrap.length else {
                    throw E2ERefusal.malformed
                }
                prevBytes = bytes
            }
            return Data("cypher-e2e-key-v1\u{0}".utf8) + E2EBytes.u32(version) + (try hexData(commit, 32))
                + E2EBytes.u64(chainSeq) + E2EBytes.lp(prevBytes) + E2EBytes.lp(by) + E2EBytes.u64(at)
        }
    }

    /// Minted by a full-control member at exactly the chain position it names.
    func verify(_ chain: E2EChainState) throws {
        guard v == 1 else { throw E2ERefusal.unsupportedFormat }
        guard version > 0, (version == 1) == (prev == nil), chainSeq > 0 else { throw E2ERefusal.malformed }
        try chain.verifySigner(from: chainSeq, to: chainSeq, by: by, bytes: try signingBytes, sig: sig)
    }

    func matches(_ key: E2EAccountKey) -> Bool {
        key.version == version && TrustHex.encode(key.commit) == commit
    }

    /// The record publishing `key`, minted by this device at chain length
    /// `chainSeq`; `prev` is the version before it (`AkRecord::mint`).
    static func mint(
        _ key: E2EAccountKey, prev: E2EAccountKey?, chainSeq: UInt64, by: String,
        sign: Curve25519.Signing.PrivateKey, at: UInt64
    ) throws -> E2EAkRecord {
        guard key.version > 0, prev?.version == (key.version > 1 ? key.version - 1 : nil) else {
            throw E2ERefusal.malformed
        }
        let wrap = try prev.map { E2EBytes.base64url(try E2EWrap.wrapRing(newer: key, older: $0)) }
        let unsigned = E2EAkRecord(
            v: 1, version: key.version, commit: TrustHex.encode(key.commit), chainSeq: chainSeq, prev: wrap, by: by,
            at: at, sig: "")
        return E2EAkRecord(
            v: 1, version: key.version, commit: unsigned.commit, chainSeq: chainSeq, prev: wrap, by: by, at: at,
            sig: try signE2E(sign, try unsigned.signingBytes))
    }
}

/// Published AK records, verified: versions `1...n`, no gaps.
struct E2EAkRecords {
    private(set) var records: [UInt32: E2EAkRecord] = [:]

    init(_ list: [E2EAkRecord], chain: E2EChainState) throws {
        for record in list {
            try record.verify(chain)
            guard records.updateValue(record, forKey: record.version) == nil else { throw E2ERefusal.malformed }
        }
        guard records.keys.sorted() == (0..<UInt32(records.count)).map({ $0 + 1 }) else { throw E2ERefusal.ringGap }
    }

    var newest: E2EAkRecord? { records.values.max { $0.version < $1.version } }

    /// §3.6: a member was removed at or after the newest version's chain
    /// length.
    func rotationDue(_ chain: E2EChainState) -> Bool {
        newest.map { chain.removed(since: $0.chainSeq) } ?? false
    }
}

// MARK: Envelopes (§3.3)

enum E2EHPKE {
    static let suite = HPKE.Ciphersuite.Curve25519_SHA256_ChachaPoly

    /// `"cypher-e2e-ak-v1\0" ‖ u32be(version) ‖ lp(to) ‖ toKey`.
    static func info(version: UInt32, to: String, toKey: Data) -> Data {
        Data("cypher-e2e-ak-v1\u{0}".utf8) + E2EBytes.u32(version) + E2EBytes.lp(to) + toKey
    }

    static func seal(_ plaintext: Data, to recipient: Data, info: Data, aad: Data) throws -> (enc: Data, ct: Data) {
        let key = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: recipient)
        var sender = try HPKE.Sender(recipientKey: key, ciphersuite: suite, info: info)
        let ct = try sender.seal(plaintext, authenticating: aad)
        return (sender.encapsulatedKey, ct)
    }

    static func open(
        _ ciphertext: Data, secret: Curve25519.KeyAgreement.PrivateKey, enc: Data, info: Data, aad: Data
    ) throws -> Data {
        do {
            var recipient = try HPKE.Recipient(privateKey: secret, ciphersuite: suite, info: info, encapsulatedKey: enc)
            return try recipient.open(ciphertext, authenticating: aad)
        } catch {
            throw E2ERefusal.envelopeOpenFailed
        }
    }
}

struct E2EKeyEnvelope: Codable, Equatable {
    static let recovery = "recovery"

    let v: Int
    let version: UInt32
    let to: String
    let toKey: String
    let enc: String
    let ct: String
    let by: String
    let at: UInt64
    let sig: String

    var signingBytes: Data {
        get throws {
            guard let ctBytes = E2EBytes.fromBase64url(ct), ctBytes.count == 48 else { throw E2ERefusal.malformed }
            return Data("cypher-e2e-env-v1\u{0}".utf8) + E2EBytes.u32(version) + E2EBytes.lp(to)
                + (try hexData(toKey, 32)) + (try hexData(enc, 32)) + ctBytes + E2EBytes.lp(by) + E2EBytes.u64(at)
        }
    }

    /// Seal `ak` to `to` at `toKey`, written by this device.
    static func seal(
        _ ak: E2EAccountKey, to: String, toKey: Data, writerId: String, sign: Curve25519.Signing.PrivateKey, at: UInt64
    ) throws -> E2EKeyEnvelope {
        let sealed = try E2EHPKE.seal(
            ak.key, to: toKey, info: E2EHPKE.info(version: ak.version, to: to, toKey: toKey), aad: ak.commit)
        let unsigned = E2EKeyEnvelope(
            v: 1, version: ak.version, to: to, toKey: TrustHex.encode(toKey), enc: TrustHex.encode(sealed.enc),
            ct: E2EBytes.base64url(sealed.ct), by: writerId, at: at, sig: "")
        return E2EKeyEnvelope(
            v: 1, version: ak.version, to: to, toKey: unsigned.toKey, enc: unsigned.enc, ct: unsigned.ct, by: writerId,
            at: at, sig: try signE2E(sign, try unsigned.signingBytes))
    }

    /// Written by a full-control member at or after the version's chain
    /// position.
    func verify(_ chain: E2EChainState, record: E2EAkRecord) throws {
        guard v == 1 else { throw E2ERefusal.unsupportedFormat }
        guard version == record.version else { throw E2ERefusal.malformed }
        try chain.verifySigner(from: record.chainSeq, by: by, bytes: try signingBytes, sig: sig)
    }

    /// Open with the recipient's X25519 key and check the key against the
    /// record's commitment.
    func open(secret: Curve25519.KeyAgreement.PrivateKey, record: E2EAkRecord) throws -> E2EAccountKey {
        guard version == record.version else { throw E2ERefusal.malformed }
        let toKeyBytes = try hexData(toKey, 32)
        guard secret.publicKey.rawRepresentation == toKeyBytes else { throw E2ERefusal.wrongRecipient }
        guard let ctBytes = E2EBytes.fromBase64url(ct) else { throw E2ERefusal.malformed }
        let plaintext = try E2EHPKE.open(
            ctBytes, secret: secret, enc: try hexData(enc, 32),
            info: E2EHPKE.info(version: version, to: to, toKey: toKeyBytes), aad: try hexData(record.commit, 32))
        guard plaintext.count == 32 else { throw E2ERefusal.envelopeOpenFailed }
        let key = E2EAccountKey(version: version, key: plaintext)
        guard record.matches(key) else { throw E2ERefusal.commitMismatch }
        return key
    }

    func isFor(_ id: String, dhPub: String) -> Bool {
        to == id && toKey == dhPub
    }
}

// MARK: The ring

/// Every AK version the device holds (Keychain `e2eKeys`).
struct E2EKeyRing: Equatable {
    private(set) var keys: [UInt32: E2EAccountKey] = [:]

    var newest: E2EAccountKey? { keys.values.max { $0.version < $1.version } }

    mutating func insert(_ key: E2EAccountKey) {
        keys[key.version] = key
    }

    /// `newest` and every version before it, walking the records' `prev`.
    static func walk(_ newest: E2EAccountKey, records: E2EAkRecords) throws -> E2EKeyRing {
        var ring = E2EKeyRing()
        var key = newest
        while true {
            guard let record = records.records[key.version] else { throw E2ERefusal.unknownAccountKey }
            guard record.matches(key) else { throw E2ERefusal.commitMismatch }
            ring.insert(key)
            guard let prev = record.prev else { return ring }
            guard let wrap = E2EBytes.fromBase64url(prev) else { throw E2ERefusal.malformed }
            key = try E2EWrap.unwrapRing(newer: key, wrap: wrap)
        }
    }

    /// Open the newest verified envelope for `to` at `secret`'s public key and
    /// walk the ring from it. `to` is the device id, or `recovery`.
    static func unlock(
        to: String, secret: Curve25519.KeyAgreement.PrivateKey, chain: E2EChainState, records: E2EAkRecords,
        envelopes: [E2EKeyEnvelope]
    ) throws -> E2EKeyRing {
        let pub = TrustHex.encode(secret.publicKey.rawRepresentation)
        var last = E2ERefusal.noEnvelope
        let mine = envelopes.filter { $0.isFor(to, dhPub: pub) }.sorted { $0.version > $1.version }
        for envelope in mine {
            guard let record = records.records[envelope.version] else { continue }
            do {
                try envelope.verify(chain, record: record)
                return try walk(try envelope.open(secret: secret, record: record), records: records)
            } catch let refusal as E2ERefusal {
                last = refusal
            }
        }
        throw last
    }

    private struct Stored: Codable {
        struct Key: Codable {
            let version: UInt32
            let key: String
        }
        let v: Int
        let keys: [Key]
    }

    /// The stored form, the same as the desktop's `e2e-keys.json`.
    var stored: Data {
        let list = keys.values.sorted { $0.version < $1.version }.map {
            Stored.Key(version: $0.version, key: TrustHex.encode($0.key))
        }
        return (try? JSONEncoder().encode(Stored(v: 1, keys: list))) ?? Data()
    }

    init() {}

    init(stored: Data) throws {
        guard let decoded = try? JSONDecoder().decode(Stored.self, from: stored) else { throw E2ERefusal.malformed }
        guard decoded.v == 1 else { throw E2ERefusal.unsupportedFormat }
        for key in decoded.keys { insert(E2EAccountKey(version: key.version, key: try hexData(key.key, 32))) }
    }
}

/// Full-control members without an envelope for `version` (§3.5).
func e2eEnvelopesDue(chain: E2EChainState, version: UInt32, envelopes: [E2EKeyEnvelope]) -> [TrustDevicePublic] {
    chain.chain.members.values
        .filter { !chain.chain.receiveOnly.contains($0.id) }
        .filter { member in !envelopes.contains { $0.version == version && $0.isFor(member.id, dhPub: member.dhPub) } }
        .sorted { $0.id < $1.id }
}
