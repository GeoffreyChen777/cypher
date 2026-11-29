// End-to-end envelopes: the iOS port of crates/e2e/src/envelope.rs — the
// 28-byte header, the associated data, the ChaCha20-Poly1305 seal/open of
// rows, checkpoints, frontiers and sealed registry fields, and the reasons a
// reader refuses one (docs/design/e2e-chats.md §4). The Rust, TypeScript and
// Swift implementations all run protocol/vectors/e2e-rows-v1.json
// (protocol/README.md).

import CryptoKit
import Foundation

/// Why a reader refused something; `reason` is the name the vectors and the
/// other implementations use (`Refusal::reason` in Rust).
struct E2ERefusal: Error, Equatable {
    let reason: String

    static let notEnvelope = E2ERefusal(reason: "not_envelope")
    static let truncated = E2ERefusal(reason: "truncated")
    static let unknownVersion = E2ERefusal(reason: "unknown_version")
    static let unknownKind = E2ERefusal(reason: "unknown_kind")
    static let unknownAlgorithm = E2ERefusal(reason: "unknown_algorithm")
    static let unknownFlags = E2ERefusal(reason: "unknown_flags")
    static let wrongKind = E2ERefusal(reason: "wrong_kind")
    static let unknownKey = E2ERefusal(reason: "unknown_key")
    static let failedAuthentication = E2ERefusal(reason: "failed_authentication")
    static let notSealed = E2ERefusal(reason: "not_sealed")
    static let tornCheckpoint = E2ERefusal(reason: "torn_checkpoint")
    static let malformed = E2ERefusal(reason: "malformed")
    static let unsupportedFormat = E2ERefusal(reason: "unsupported_format")
    static let badSignature = E2ERefusal(reason: "bad_signature")
    static let chainBehind = E2ERefusal(reason: "chain_behind")
    static let signerNotMember = E2ERefusal(reason: "signer_not_member")
    static let signerReceiveOnly = E2ERefusal(reason: "signer_receive_only")
    static let commitMismatch = E2ERefusal(reason: "commit_mismatch")
    static let wrongRecipient = E2ERefusal(reason: "wrong_recipient")
    static let envelopeOpenFailed = E2ERefusal(reason: "envelope_open_failed")
    static let noEnvelope = E2ERefusal(reason: "no_envelope")
    static let ringGap = E2ERefusal(reason: "ring_gap")
    static let unknownAccountKey = E2ERefusal(reason: "unknown_account_key")
    static let wrongPassphrase = E2ERefusal(reason: "wrong_passphrase")
    static let passphraseTooShort = E2ERefusal(reason: "passphrase_too_short")
    static let badKdfParams = E2ERefusal(reason: "bad_kdf_params")
}

/// Byte helpers: big-endian integers, `lp(x) = u32be(len) ‖ x`, base64url
/// without padding.
enum E2EBytes {
    static func u32(_ value: UInt32) -> Data {
        withUnsafeBytes(of: value.bigEndian) { Data($0) }
    }

    static func u64(_ value: UInt64) -> Data {
        withUnsafeBytes(of: value.bigEndian) { Data($0) }
    }

    static func lp(_ bytes: Data) -> Data {
        u32(UInt32(bytes.count)) + bytes
    }

    static func lp(_ text: String) -> Data {
        lp(Data(text.utf8))
    }

    static func readU32(_ bytes: [UInt8], at offset: Int) -> UInt32 {
        bytes[offset..<offset + 4].reduce(0) { $0 << 8 | UInt32($1) }
    }

    static func base64url(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    /// Strict: the URL-safe alphabet, no padding.
    static func fromBase64url(_ text: String) -> Data? {
        guard text.utf8.allSatisfy({ $0 == 0x2D || $0 == 0x5F || isAlphanumeric($0) }) else { return nil }
        var standard = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        guard standard.count % 4 != 1 else { return nil }
        standard += String(repeating: "=", count: (4 - standard.count % 4) % 4)
        return Data(base64Encoded: standard)
    }

    private static func isAlphanumeric(_ byte: UInt8) -> Bool {
        (0x30...0x39).contains(byte) || (0x41...0x5A).contains(byte) || (0x61...0x7A).contains(byte)
    }

    static func random(_ count: Int) -> Data {
        var bytes = [UInt8](repeating: 0, count: count)
        let status = SecRandomCopyBytes(kSecRandomDefault, count, &bytes)
        precondition(status == errSecSuccess, "the system CSPRNG must be available")
        return Data(bytes)
    }
}

enum E2EKind: UInt8, CaseIterable {
    case row = 1
    case checkpoint = 2
    case frontier = 3
    case field = 4
    /// Reserved (§4.7).
    case blob = 5
    case attachment = 6
    case presence = 7

    var name: String {
        switch self {
        case .row: return "row"
        case .checkpoint: return "checkpoint"
        case .frontier: return "frontier"
        case .field: return "field"
        case .blob: return "blob"
        case .attachment: return "attachment"
        case .presence: return "presence"
        }
    }
}

/// A chat, workspace or store key and its 8-byte id.
struct E2EContentKey: Equatable {
    let id: Data
    let key: Data

    init(id: Data, key: Data) {
        precondition(id.count == 8 && key.count == 32)
        self.id = Data(id)
        self.key = Data(key)
    }

    static func generate() -> E2EContentKey {
        E2EContentKey(id: E2EBytes.random(8), key: E2EBytes.random(32))
    }

    var symmetric: SymmetricKey { SymmetricKey(data: key) }
}

/// What an envelope is bound to, as the reader knows it (§4.3).
enum E2EBinding: Equatable {
    case row(chatId: String, room: String, batchId: String, device: String)
    case checkpoint(chatId: String, room: String, seqCovered: UInt64)
    case frontier(chatId: String, room: String, seqCovered: UInt64)
    case field(rowKind: String, rowId: String, fieldName: String)

    var kind: E2EKind {
        switch self {
        case .row: return .row
        case .checkpoint: return .checkpoint
        case .frontier: return .frontier
        case .field: return .field
        }
    }

    var bytes: Data {
        switch self {
        case .row(let chatId, let room, let batchId, let device):
            return E2EBytes.lp(chatId) + E2EBytes.lp(room) + E2EBytes.lp(batchId) + E2EBytes.lp(device)
        case .checkpoint(let chatId, let room, let seq), .frontier(let chatId, let room, let seq):
            return E2EBytes.lp(chatId) + E2EBytes.lp(room) + E2EBytes.u64(seq)
        case .field(let rowKind, let rowId, let fieldName):
            return E2EBytes.lp(rowKind) + E2EBytes.lp(rowId) + E2EBytes.lp(fieldName)
        }
    }
}

struct E2EHeader: Equatable {
    static let magic: [UInt8] = [0x43, 0x59, 0x45, 0x31]  // "CYE1"
    static let length = 28
    static let overhead = 44

    let kind: E2EKind
    let keyId: Data
    let nonce: Data

    /// The structural check: magic, version, kind, algorithm, flags and the
    /// minimum length. No key is needed.
    static func parse(_ envelope: Data) throws -> E2EHeader {
        let bytes = [UInt8](envelope.prefix(length))
        guard bytes.count >= 4, Array(bytes[0..<4]) == magic else { throw E2ERefusal.notEnvelope }
        guard bytes.count >= length else { throw E2ERefusal.truncated }
        guard bytes[4] == 1 else { throw E2ERefusal.unknownVersion }
        guard let kind = E2EKind(rawValue: bytes[5]) else { throw E2ERefusal.unknownKind }
        guard bytes[6] == 1 else { throw E2ERefusal.unknownAlgorithm }
        guard bytes[7] == 0 else { throw E2ERefusal.unknownFlags }
        guard envelope.count >= overhead else { throw E2ERefusal.truncated }
        return E2EHeader(kind: kind, keyId: Data(bytes[8..<16]), nonce: Data(bytes[16..<28]))
    }

    /// `parse` plus the kind the context expects.
    static func check(_ envelope: Data, expected: E2EKind) throws -> E2EHeader {
        let header = try parse(envelope)
        guard header.kind == expected else { throw E2ERefusal.wrongKind }
        return header
    }

    var encoded: Data {
        Data(Self.magic) + Data([1, kind.rawValue, 1, 0]) + keyId + nonce
    }
}

enum E2EEnvelope {
    static let room = "e2e1"
    static let fieldPrefix = "e2e1:"
    static let checkpointIdLength = 16
    private static let aadDomain = Data("cypher-e2e-v1\u{0}".utf8)

    static func aad(header: Data, binding: E2EBinding) -> Data {
        aadDomain + Data(header.prefix(E2EHeader.length)) + binding.bytes
    }

    /// Seal under `key`; `nonce` only for the vectors (a fresh random one
    /// otherwise — a nonce must never repeat under one key).
    static func seal(_ plaintext: Data, key: E2EContentKey, binding: E2EBinding, nonce: Data? = nil) throws -> Data {
        let nonce = nonce ?? E2EBytes.random(12)
        let header = E2EHeader(kind: binding.kind, keyId: key.id, nonce: nonce).encoded
        let box = try ChaChaPoly.seal(
            plaintext, using: key.symmetric, nonce: ChaChaPoly.Nonce(data: nonce),
            authenticating: aad(header: header, binding: binding))
        return header + box.ciphertext + box.tag
    }

    /// Open with whichever of `keys` the header's key id names.
    static func open(_ envelope: Data, keys: [E2EContentKey], binding: E2EBinding) throws -> Data {
        let envelope = Data(envelope)
        let header = try E2EHeader.check(envelope, expected: binding.kind)
        guard let key = keys.first(where: { $0.id == header.keyId }) else { throw E2ERefusal.unknownKey }
        do {
            let body = envelope.dropFirst(E2EHeader.length)
            let box = try ChaChaPoly.SealedBox(
                nonce: ChaChaPoly.Nonce(data: header.nonce), ciphertext: Data(body.dropLast(16)),
                tag: Data(body.suffix(16)))
            return try ChaChaPoly.open(
                box, using: key.symmetric, authenticating: aad(header: envelope, binding: binding))
        } catch {
            throw E2ERefusal.failedAuthentication
        }
    }

    // MARK: Checkpoints and frontiers (§4.4)

    /// `checkpointId ‖ u32be(len(frontier)) ‖ frontier ‖ snapshot`.
    static func checkpointPlaintext(id: Data, frontier: Data, snapshot: Data) -> Data {
        id + E2EBytes.u32(UInt32(frontier.count)) + frontier + snapshot
    }

    /// `checkpointId ‖ frontier`.
    static func frontierPlaintext(id: Data, frontier: Data) -> Data {
        id + frontier
    }

    static func parseCheckpoint(_ plaintext: Data) throws -> (id: Data, frontier: Data, snapshot: Data) {
        let bytes = [UInt8](plaintext)
        guard bytes.count >= checkpointIdLength + 4 else { throw E2ERefusal.malformed }
        let length = Int(E2EBytes.readU32(bytes, at: checkpointIdLength))
        let start = checkpointIdLength + 4
        guard bytes.count - start >= length else { throw E2ERefusal.malformed }
        return (
            Data(bytes[0..<checkpointIdLength]), Data(bytes[start..<start + length]), Data(bytes[(start + length)...])
        )
    }

    static func parseFrontier(_ plaintext: Data) throws -> (id: Data, frontier: Data) {
        let bytes = [UInt8](plaintext)
        guard bytes.count >= checkpointIdLength else { throw E2ERefusal.malformed }
        return (Data(bytes[0..<checkpointIdLength]), Data(bytes[checkpointIdLength...]))
    }

    /// Whether a downloaded checkpoint belongs to the advertised frontier; a
    /// torn pair is dialled again.
    static func sameCheckpoint(_ checkpoint: Data, frontier: Data) throws {
        let c = try parseCheckpoint(checkpoint)
        let f = try parseFrontier(frontier)
        guard c.id == f.id, c.frontier == f.frontier else { throw E2ERefusal.tornCheckpoint }
    }

    // MARK: Sealed registry fields (§4.6)

    /// `"e2e1:" ‖ base64url(envelope)` of the field's JSON bytes.
    static func sealField(
        _ json: Data, key: E2EContentKey, rowKind: String, rowId: String, fieldName: String, nonce: Data? = nil
    ) throws -> String {
        let binding = E2EBinding.field(rowKind: rowKind, rowId: rowId, fieldName: fieldName)
        return fieldPrefix + E2EBytes.base64url(try seal(json, key: key, binding: binding, nonce: nonce))
    }

    /// The field's JSON bytes.
    static func openField(
        _ sealed: String, keys: [E2EContentKey], rowKind: String, rowId: String, fieldName: String
    ) throws -> Data {
        guard sealed.hasPrefix(fieldPrefix),
            let envelope = E2EBytes.fromBase64url(String(sealed.dropFirst(fieldPrefix.count)))
        else { throw E2ERefusal.notSealed }
        let binding = E2EBinding.field(rowKind: rowKind, rowId: rowId, fieldName: fieldName)
        return try open(envelope, keys: keys, binding: binding)
    }

    /// UTF-16 units a sealed value of `plaintextBytes` JSON bytes takes in a
    /// registry op (§4.8): `ceil(4(n + 44)/3) + 5`.
    static func sealedFieldUnits(_ plaintextBytes: Int) -> Int {
        (4 * (plaintextBytes + E2EHeader.overhead) + 2) / 3 + fieldPrefix.count
    }
}
