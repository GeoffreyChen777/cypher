// The recovery passphrase: the iOS port of crates/e2e/src/recovery.rs —
// normalisation, Argon2id (the vendored reference C, Vendor/Argon2) into a
// seed, HKDF into the recovery X25519 key pair, and the signed recovery
// record (docs/design/e2e-chats.md §3.7). The Rust, TypeScript and Swift
// implementations all run protocol/vectors/e2e-keys-v1.json
// (protocol/README.md).

import CryptoKit
import Foundation

enum E2ERecovery {
    /// The fewest Unicode scalar values a normalised passphrase may have.
    static let minimumCharacters = 12
    static let defaultMemoryKiB: UInt32 = 65_536
    static let defaultPasses: UInt32 = 3
    static let defaultLanes: UInt32 = 1
    private static let crockford = Array("0123456789ABCDEFGHJKMNPQRSTVWXYZ")

    /// NFKC, trimmed, every run of (Unicode `White_Space`) whitespace one
    /// space.
    static func normalize(_ passphrase: String) -> String {
        var words: [String] = []
        var word = String.UnicodeScalarView()
        for scalar in passphrase.precomposedStringWithCompatibilityMapping.unicodeScalars {
            if scalar.properties.isWhitespace {
                if !word.isEmpty { words.append(String(word)) }
                word = String.UnicodeScalarView()
            } else {
                word.append(scalar)
            }
        }
        if !word.isEmpty { words.append(String(word)) }
        return words.joined(separator: " ")
    }

    /// The normalised passphrase, if it is long enough.
    static func validate(_ passphrase: String) throws -> String {
        let normalized = normalize(passphrase)
        guard normalized.unicodeScalars.count >= minimumCharacters else { throw E2ERefusal.passphraseTooShort }
        return normalized
    }

    /// "Suggest one": 20 random Crockford base32 symbols, `XXXX-XXXX-…`.
    static func suggest() -> String {
        let symbols = E2EBytes.random(20).map { crockford[Int($0 & 31)] }
        return stride(from: 0, to: 20, by: 4).map { String(symbols[$0..<$0 + 4]) }.joined(separator: "-")
    }

    /// Raw Argon2id (version 0x13) through the reference implementation, with
    /// RFC 9106's optional secret and associated data.
    static func argon2id(
        password: Data, salt: Data, secret: Data = Data(), associatedData: Data = Data(), memoryKiB: UInt32,
        passes: UInt32, lanes: UInt32, length: Int = 32
    ) throws -> Data {
        var out = [UInt8](repeating: 0, count: length)
        var pwd = [UInt8](password)
        var saltBytes = [UInt8](salt)
        var secretBytes = [UInt8](secret)
        var ad = [UInt8](associatedData)
        let status = out.withUnsafeMutableBufferPointer { outPtr in
            pwd.withUnsafeMutableBufferPointer { pwdPtr in
                saltBytes.withUnsafeMutableBufferPointer { saltPtr in
                    secretBytes.withUnsafeMutableBufferPointer { secretPtr in
                        ad.withUnsafeMutableBufferPointer { adPtr in
                            var context = argon2_context(
                                out: outPtr.baseAddress, outlen: UInt32(length),
                                pwd: pwdPtr.baseAddress, pwdlen: UInt32(pwdPtr.count),
                                salt: saltPtr.baseAddress, saltlen: UInt32(saltPtr.count),
                                secret: secretPtr.count > 0 ? secretPtr.baseAddress : nil,
                                secretlen: UInt32(secretPtr.count),
                                ad: adPtr.count > 0 ? adPtr.baseAddress : nil, adlen: UInt32(adPtr.count),
                                t_cost: passes, m_cost: memoryKiB, lanes: lanes, threads: lanes,
                                version: UInt32(ARGON2_VERSION_13.rawValue), allocate_cbk: nil, free_cbk: nil,
                                flags: 0)
                            return argon2_ctx(&context, Argon2_id)
                        }
                    }
                }
            }
        }
        for i in pwd.indices { pwd[i] = 0 }
        guard status == ARGON2_OK.rawValue else { throw E2ERefusal.badKdfParams }
        return Data(out)
    }

    /// `Argon2id(normalize(passphrase), salt, m, t, p, 32)`.
    static func seed(_ passphrase: String, kdf: E2EKdfParams) throws -> Data {
        try kdf.check()
        let normalized = try validate(passphrase)
        return try argon2id(
            password: Data(normalized.utf8), salt: try kdf.saltBytes, memoryKiB: kdf.m, passes: kdf.t, lanes: kdf.p)
    }

    /// `HKDF-SHA256(seed, salt = "", info = "cypher-e2e-recovery-x25519-v1")`
    /// → the recovery X25519 secret.
    static func key(seed: Data) throws -> Curve25519.KeyAgreement.PrivateKey {
        let derived = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: SymmetricKey(data: seed), salt: Data(),
            info: Data("cypher-e2e-recovery-x25519-v1".utf8), outputByteCount: 32)
        return try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: derived.withUnsafeBytes { Data($0) })
    }

    /// Argon2id then HKDF: about a second on a phone. Run it off the main
    /// actor.
    static func key(_ passphrase: String, kdf: E2EKdfParams) throws -> Curve25519.KeyAgreement.PrivateKey {
        try key(seed: try seed(passphrase, kdf: kdf))
    }
}

struct E2EKdfParams: Codable, Equatable {
    let alg: String
    let m: UInt32
    let t: UInt32
    let p: UInt32
    let salt: String

    static func generate() -> E2EKdfParams {
        E2EKdfParams(
            alg: "argon2id", m: E2ERecovery.defaultMemoryKiB, t: E2ERecovery.defaultPasses,
            p: E2ERecovery.defaultLanes, salt: TrustHex.encode(E2EBytes.random(16)))
    }

    var saltBytes: Data {
        get throws {
            guard salt.utf8.count == 32, salt.lowercased() == salt, let bytes = TrustHex.decode(salt) else {
                throw E2ERefusal.malformed
            }
            return bytes
        }
    }

    /// The bounds every implementation accepts: a record is data from the
    /// Edge, and the phone must not be made to allocate gigabytes.
    func check() throws {
        guard alg == "argon2id", (19_456...262_144).contains(m), (1...10).contains(t), (1...4).contains(p) else {
            throw E2ERefusal.badKdfParams
        }
    }
}

/// The recovery record (`e2e_recovery`), replaced by compare-and-swap on
/// `rev`.
struct E2ERecoveryRecord: Codable, Equatable {
    let v: Int
    let rev: UInt32
    let kdf: E2EKdfParams
    let pub: String
    let by: String
    let at: UInt64
    let sig: String

    var signingBytes: Data {
        get throws {
            guard pub.utf8.count == 64, let pubBytes = TrustHex.decode(pub) else { throw E2ERefusal.malformed }
            return Data("cypher-e2e-rec-v1\u{0}".utf8) + E2EBytes.u32(rev) + E2EBytes.lp(kdf.alg)
                + E2EBytes.u32(kdf.m) + E2EBytes.u32(kdf.t) + E2EBytes.u32(kdf.p) + (try kdf.saltBytes) + pubBytes
                + E2EBytes.lp(by) + E2EBytes.u64(at)
        }
    }

    /// Shape, parameters and the signature of a current full-control member.
    func verify(_ chain: E2EChainState) throws {
        guard v == 1 else { throw E2ERefusal.unsupportedFormat }
        try kdf.check()
        try chain.verifySigner(from: chain.length, by: by, bytes: try signingBytes, sig: sig)
    }

    /// Derive the key pair from `passphrase` and check it is this record's.
    func unlock(_ passphrase: String) throws -> Curve25519.KeyAgreement.PrivateKey {
        let key = try E2ERecovery.key(passphrase, kdf: kdf)
        guard TrustHex.encode(key.publicKey.rawRepresentation) == pub else { throw E2ERefusal.wrongPassphrase }
        return key
    }

    /// A new record for `passphrase` (set up, or change): fresh salt and key.
    static func create(
        _ passphrase: String, rev: UInt32, writerId: String, sign: Curve25519.Signing.PrivateKey, at: UInt64
    ) throws -> (record: E2ERecoveryRecord, key: Curve25519.KeyAgreement.PrivateKey) {
        let kdf = E2EKdfParams.generate()
        let key = try E2ERecovery.key(passphrase, kdf: kdf)
        let unsigned = E2ERecoveryRecord(
            v: 1, rev: rev, kdf: kdf, pub: TrustHex.encode(key.publicKey.rawRepresentation), by: writerId, at: at,
            sig: "")
        let sig = TrustHex.encode(try sign.signature(for: try unsigned.signingBytes))
        return (
            E2ERecoveryRecord(v: 1, rev: rev, kdf: kdf, pub: unsigned.pub, by: writerId, at: at, sig: sig), key
        )
    }
}
