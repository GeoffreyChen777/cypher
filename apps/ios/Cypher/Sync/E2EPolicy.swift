// The account's default for new chats and the readiness rule: the iOS port
// of crates/e2e/src/policy.rs (docs/design/e2e-chats.md §3.10, §8.2). The
// Rust, TypeScript and Swift implementations all run
// protocol/vectors/e2e-keys-v1.json (protocol/README.md).
//
// The Worker var `E2E_NEW_CHATS` only decides what the app offers; what new
// chats are is the signed policy record, and the phone keeps the highest
// `rev` it has seen.

import CryptoKit
import Foundation

struct E2EPolicyRecord: Codable, Equatable {
    let v: Int
    let rev: UInt32
    /// `encrypted` or `plain`.
    let newChats: String
    let since: UInt64
    let by: String
    let at: UInt64
    let sig: String

    var signingBytes: Data {
        Data("cypher-e2e-pol-v1\u{0}".utf8) + E2EBytes.u32(rev) + E2EBytes.lp(newChats) + E2EBytes.u64(since)
            + E2EBytes.lp(by) + E2EBytes.u64(at)
    }

    /// Signed by a current full-control member.
    func verify(_ chain: E2EChainState) throws {
        guard v == 1 else { throw E2ERefusal.unsupportedFormat }
        guard newChats == "encrypted" || newChats == "plain" else { throw E2ERefusal.malformed }
        try chain.verifySigner(from: chain.length, by: by, bytes: signingBytes, sig: sig)
    }

    /// A record this device signs (Settings › Encryption › Encrypt new
    /// chats).
    static func create(
        newChats: String, rev: UInt32, since: UInt64, by: String, sign: Curve25519.Signing.PrivateKey, at: UInt64
    ) throws -> E2EPolicyRecord {
        let unsigned = E2EPolicyRecord(v: 1, rev: rev, newChats: newChats, since: since, by: by, at: at, sig: "")
        return E2EPolicyRecord(
            v: 1, rev: rev, newChats: newChats, since: since, by: by, at: at,
            sig: TrustHex.encode(try sign.signature(for: unsigned.signingBytes)))
    }

    /// The record to keep: the higher `rev`; absence never replaces one.
    static func newest(held: E2EPolicyRecord?, fetched: E2EPolicyRecord?) -> E2EPolicyRecord? {
        guard let held else { return fetched }
        guard let fetched, fetched.rev > held.rev else { return held }
        return fetched
    }

    /// §3.10's downgrade check: a chat without `e2e` that this device has
    /// seen encrypted, or created after the account went encrypted, is
    /// suspect until its host confirms it.
    static func downgradeSuspect(
        policy: E2EPolicyRecord?, chatCreatedAt: UInt64, chatHasE2E: Bool, seenEncrypted: Bool
    ) -> Bool {
        if chatHasE2E { return false }
        if seenEncrypted { return true }
        guard let policy else { return false }
        return policy.newChats == "encrypted" && chatCreatedAt > policy.since
    }
}

/// What the readiness rule reads; the vectors' `input`.
struct E2EReadinessInput: Codable {
    struct Member: Codable {
        let id: String
        let dhPub: String
        let receiveOnly: Bool
    }

    struct Holder: Codable {
        let to: String
        let toKey: String
        let version: UInt32
    }

    struct Client: Codable, Equatable, Sendable {
        let device: String
        let at: UInt64
        let caps: [String]
    }

    /// `E2E_NEW_CHATS`: `off`, `manual` or `auto`.
    let `switch`: String
    let newestVersion: UInt32?
    let recovery: Bool
    let members: [Member]
    let removed: [String]
    let envelopes: [Holder]
    let clients: [Client]
    let now: UInt64
}

struct E2EReadiness: Codable, Equatable {
    struct Blocker: Codable, Equatable {
        let device: String
        /// `olderCypher`, `notInGroup` or `noKey`.
        let reason: String
        let seenAt: UInt64
    }

    let ready: Bool
    /// `switchNotAuto`, `noAccountKey`, `noRecovery`.
    let missing: [String]
    let blockers: [Blocker]

    static let activeMilliseconds: UInt64 = 30 * 24 * 60 * 60 * 1000

    /// §8.2: the switch is `auto`, an AK and a recovery record exist, and
    /// every active device declared `e2e1`, is a member and holds an envelope
    /// for the newest version. Receive-only members the owner hasn't allowed
    /// and removed devices don't count.
    static func of(_ input: E2EReadinessInput) -> E2EReadiness {
        var missing: [String] = []
        if input.switch != "auto" { missing.append("switchNotAuto") }
        if input.newestVersion == nil { missing.append("noAccountKey") }
        if !input.recovery { missing.append("noRecovery") }
        var newestHello: [String: E2EReadinessInput.Client] = [:]
        for client in input.clients where input.now - min(client.at, input.now) <= activeMilliseconds {
            if let seen = newestHello[client.device], seen.at >= client.at { continue }
            newestHello[client.device] = client
        }
        func holds(_ member: E2EReadinessInput.Member) -> Bool {
            guard let version = input.newestVersion else { return false }
            return input.envelopes.contains { $0.version == version && $0.to == member.id && $0.toKey == member.dhPub }
        }
        var blockers: [Blocker] = []
        for client in newestHello.values.sorted(by: { $0.device < $1.device }) {
            let member = input.members.first { $0.id == client.device }
            let reason: String
            if member == nil && input.removed.contains(client.device) {
                continue
            } else if let member, member.receiveOnly && !holds(member) {
                continue
            } else if !client.caps.contains("e2e1") {
                reason = "olderCypher"
            } else if let member {
                if holds(member) { continue }
                reason = "noKey"
            } else {
                reason = "notInGroup"
            }
            blockers.append(Blocker(device: client.device, reason: reason, seenAt: client.at))
        }
        return E2EReadiness(ready: missing.isEmpty && blockers.isEmpty, missing: missing, blockers: blockers)
    }

    /// Whether a full-control desktop writes `newChats: encrypted` now — the
    /// phone never does, but shows the same state.
    func autoPolicyDue(policy: E2EPolicyRecord?) -> Bool {
        ready && policy == nil
    }
}
