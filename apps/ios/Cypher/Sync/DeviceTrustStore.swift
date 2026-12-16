// The phone's place in the account's device trust group — the joining side
// of crates/engine/src/device_trust.rs. It keeps the phone's keys in the
// Keychain (this device only), keeps the group's chain in step with the edge
// (fast-forward only: a copy that rewrites an entry the phone holds is a
// conflict, never adopted), and joins with a code shown on a paired desktop.
// DeviceRelayClient asks it for each host's Noise key.
//
// The phone never founds the group or approves other devices: desktops do.
// docs/design/device-trust.md describes the protocol.

import CryptoKit
import Foundation
import Observation

/// `GET /trust/chain`: the verified device trust log plus the TrustRoom's
/// piggybacked E2E key head (`e2eHead`, omitted by older Workers).
struct TrustChainResponse: Sendable {
    var entries: [TrustEntry]
    var e2eHead: E2EHead?
}

/// What the store needs from the edge's TrustRoom (`/trust/*`). Tests
/// substitute an in-memory edge.
protocol TrustEdge: Sendable {
    func chain() async throws -> [TrustEntry]
    func chainResponse() async throws -> TrustChainResponse
    func put(mailbox: String, slot: String, body: Data) async throws
    func get(mailbox: String, slot: String) async throws -> Data?
    func delete(mailbox: String) async throws
}

extension TrustEdge {
    func chainResponse() async throws -> TrustChainResponse {
        TrustChainResponse(entries: try await chain(), e2eHead: nil)
    }
}

enum TrustEdgeError: LocalizedError {
    case signedOut
    case http(Int)

    var errorDescription: String? {
        switch self {
        case .signedOut: return "Not signed in"
        case .http(let status): return "The server answered \(status)"
        }
    }
}

struct HTTPTrustEdge: TrustEdge {
    let edgeURL: URL
    let token: @Sendable () async -> String?

    private func request(_ method: String, _ path: String, body: Data? = nil) async throws -> (Data, Int) {
        guard let token = await token() else { throw TrustEdgeError.signedOut }
        var request = URLRequest(url: edgeURL.appending(path: "trust/\(path)"))
        request.httpMethod = method
        request.timeoutInterval = 15
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        return (data, (response as? HTTPURLResponse)?.statusCode ?? 0)
    }

    func chainResponse() async throws -> TrustChainResponse {
        struct Chain: Decodable {
            let entries: [TrustEntry]
            let e2eHead: E2EHead?

            private enum Keys: String, CodingKey { case entries, e2eHead }

            init(from decoder: Decoder) throws {
                let c = try decoder.container(keyedBy: Keys.self)
                entries = try c.decode([TrustEntry].self, forKey: .entries)
                // A malformed or absent e2eHead costs only the hint, never the chain read.
                e2eHead = (try? c.decodeIfPresent(E2EHead.self, forKey: .e2eHead)) ?? nil
            }
        }
        let (data, status) = try await request("GET", "chain")
        guard status == 200 else { throw TrustEdgeError.http(status) }
        let decoded = try JSONDecoder().decode(Chain.self, from: data)
        return TrustChainResponse(entries: decoded.entries, e2eHead: decoded.e2eHead)
    }

    func chain() async throws -> [TrustEntry] {
        try await chainResponse().entries
    }

    func put(mailbox: String, slot: String, body: Data) async throws {
        let (_, status) = try await request("PUT", "pairing/\(mailbox)/\(slot)", body: body)
        guard status == 200 else { throw TrustEdgeError.http(status) }
    }

    func get(mailbox: String, slot: String) async throws -> Data? {
        let (data, status) = try await request("GET", "pairing/\(mailbox)/\(slot)")
        if status == 404 { return nil }
        guard status == 200 else { throw TrustEdgeError.http(status) }
        return data
    }

    func delete(mailbox: String) async throws {
        _ = try await request("DELETE", "pairing/\(mailbox)")
    }
}

// The TrustRoom's end-to-end key records (docs/design/e2e-chats.md, "Step 3:
// Edge as built"): what E2EKeyring syncs envelopes, the recovery record and
// the policy through.
extension HTTPTrustEdge: E2EEdge {
    private struct Conflict: Decodable { let error: String? }
    private struct Invalid: Decodable { let reason: String? }

    private func send(_ method: String, _ path: String, _ body: some Encodable) async throws -> (Data, Int) {
        try await request(method, path, body: try JSONEncoder().encode(body))
    }

    /// 200 → done, 409 `conflict` → the compare-and-swap lost; anything else
    /// throws.
    private func swap(_ answer: (Data, Int)) throws -> E2ESwap {
        let (data, status) = answer
        switch status {
        case 200: return .done
        case 409 where (try? JSONDecoder().decode(Conflict.self, from: data))?.error == "conflict": return .conflict
        default: throw Self.failure(data, status)
        }
    }

    private static func failure(_ data: Data, _ status: Int) -> Error {
        if status == 400, let reason = (try? JSONDecoder().decode(Invalid.self, from: data))?.reason {
            return E2EEdgeError.invalid(reason)
        }
        return E2EEdgeError.http(status)
    }

    func e2e() async throws -> E2ESnapshot {
        let (data, status) = try await request("GET", "e2e")
        guard status == 200 else { throw Self.failure(data, status) }
        return try JSONDecoder().decode(E2ESnapshot.self, from: data)
    }

    func postKey(expect: UInt32, key: E2EAkRecord, envelopes: [E2EKeyEnvelope]) async throws -> E2ESwap {
        struct Body: Encodable {
            let expect: UInt32
            let key: E2EAkRecord
            let envelopes: [E2EKeyEnvelope]
        }
        return try swap(try await send("POST", "e2e/keys", Body(expect: expect, key: key, envelopes: envelopes)))
    }

    func putEnvelopes(_ envelopes: [E2EKeyEnvelope]) async throws {
        struct Body: Encodable { let envelopes: [E2EKeyEnvelope] }
        let (data, status) = try await send("PUT", "e2e/envelopes", Body(envelopes: envelopes))
        guard status == 200 else { throw Self.failure(data, status) }
    }

    func putRecovery(expectRev: UInt32, recovery: E2ERecoveryRecord, envelopes: [E2EKeyEnvelope]) async throws
        -> E2ESwap
    {
        struct Body: Encodable {
            let expectRev: UInt32
            let recovery: E2ERecoveryRecord
            let envelopes: [E2EKeyEnvelope]
        }
        return try swap(
            try await send(
                "PUT", "e2e/recovery", Body(expectRev: expectRev, recovery: recovery, envelopes: envelopes)))
    }

    func putPolicy(expectRev: UInt32, policy: E2EPolicyRecord) async throws -> E2ESwap {
        struct Body: Encodable {
            let expectRev: UInt32
            let policy: E2EPolicyRecord
        }
        return try swap(try await send("PUT", "e2e/policy", Body(expectRev: expectRev, policy: policy)))
    }
}

/// The phone's two private keys.
struct TrustKeys {
    let sign: Curve25519.Signing.PrivateKey
    let dh: Curve25519.KeyAgreement.PrivateKey

    func record(id: String, name: String) -> TrustDevicePublic {
        TrustDevicePublic(
            id: id, name: name,
            signPub: TrustHex.encode(sign.publicKey.rawRepresentation),
            dhPub: TrustHex.encode(dh.publicKey.rawRepresentation))
    }
}

/// Where the phone keeps its keys. Injectable so tests don't touch the
/// Keychain.
protocol TrustKeyStore: Sendable {
    func load(deviceId: String) -> TrustKeys?
    func save(_ keys: TrustKeys, deviceId: String)
}

struct KeychainTrustKeyStore: TrustKeyStore {
    private struct Stored: Codable {
        let deviceId: String
        let sign: String
        let dh: String
    }

    func load(deviceId: String) -> TrustKeys? {
        guard let text = Keychain.load(key: "deviceTrustKeys"),
            let stored = try? JSONDecoder().decode(Stored.self, from: Data(text.utf8)),
            stored.deviceId == deviceId,
            let sign = TrustHex.decode(stored.sign).flatMap({
                try? Curve25519.Signing.PrivateKey(rawRepresentation: $0)
            }),
            let dh = TrustHex.decode(stored.dh).flatMap({
                try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: $0)
            })
        else { return nil }
        return TrustKeys(sign: sign, dh: dh)
    }

    func save(_ keys: TrustKeys, deviceId: String) {
        let stored = Stored(
            deviceId: deviceId,
            sign: TrustHex.encode(keys.sign.rawRepresentation),
            dh: TrustHex.encode(keys.dh.rawRepresentation))
        guard let data = try? JSONEncoder().encode(stored) else { return }
        Keychain.save(String(decoding: data, as: UTF8.self), key: "deviceTrustKeys", thisDeviceOnly: true)
    }
}

/// When the phone reads the trust chain next (T1, docs/design/do-cost.md),
/// the same rules as the engine's background sync (device_trust.rs):
/// every minute, or every 30 minutes while the joined registry session
/// carries chain heads; at once when a head differs from the local chain; a
/// minute after the session ends, unless a rejoin's head matches. So the
/// phone is never more than a minute without either a joined session that
/// carries heads or a chain read. The head is a hint only: the read still
/// verifies the chain and adopts only an extension of the phone's own.
struct TrustSyncPacer {
    static let resync: Duration = .seconds(60)
    static let safety: Duration = .seconds(30 * 60)

    typealias Instant = ContinuousClock.Instant

    private(set) var due: Instant
    /// The joined registry session has reported a head.
    private(set) var carried = false
    private var lastSync: Instant?

    init(due: Instant) { self.due = due }

    /// A read finished. A failed one is retried within the minute even while
    /// heads are carried: the change it was fetching may be the one pushed.
    mutating func synced(at now: Instant, ok: Bool = true) {
        guard ok else {
            due = now + Self.resync
            return
        }
        lastSync = now
        due = now + (carried ? Self.safety : Self.resync)
    }

    mutating func joined(at now: Instant) { dropCarried(at: now) }

    mutating func left(at now: Instant) { dropCarried(at: now) }

    mutating func head(_ length: UInt64, local: UInt64, at now: Instant) {
        carried = true
        if length != local {
            due = now
        } else if let lastSync {
            due = lastSync + Self.safety
        }
    }

    private mutating func dropCarried(at now: Instant) {
        carried = false
        due = min(due, now + Self.resync)
    }
}

@MainActor
@Observable
final class DeviceTrustStore {
    enum Phase: Equatable {
        /// Not synced with the server yet.
        case unknown
        /// The account has a group and this phone isn't in it.
        case unpaired
        case paired
        /// This phone's keys were removed from the group.
        case removed
    }

    static let pollInterval: Duration = .seconds(2)
    static let joinTimeout: Duration = .seconds(15 * 60)

    private(set) var phase: Phase = .unknown
    private(set) var members: [TrustDevicePublic] = []
    private(set) var requirePaired = false
    private(set) var joining = false
    private(set) var conflict = false
    var error: String?

    let deviceId: String
    let deviceName: String
    private let edge: TrustEdge
    private let keyStore: TrustKeyStore
    private let chainURL: URL?
    @ObservationIgnored private(set) var keys: TrustKeys
    @ObservationIgnored private var chain = TrustChain()
    @ObservationIgnored private var groupExists = false
    @ObservationIgnored private var syncTask: Task<Void, Never>?
    @ObservationIgnored private var joinTask: Task<Void, Never>?
    @ObservationIgnored private var pacer = TrustSyncPacer(due: ContinuousClock.now)
    /// The background loop's current wait; cancelled to re-plan at once.
    @ObservationIgnored private var sleeper: Task<Void, Never>?
    /// Told after the phone adopts a new chain (E2EKeyring re-reads its
    /// records against it).
    @ObservationIgnored var onChainChange: (() -> Void)?
    /// Told when `GET /trust/chain` carries the TrustRoom's `e2eHead` hint
    /// (T2, docs/design/do-cost.md).
    @ObservationIgnored var onE2EHead: ((E2EHead) -> Void)?

    init(
        deviceId: String, deviceName: String, userId: String, edge: TrustEdge,
        keyStore: TrustKeyStore = KeychainTrustKeyStore(), chainDirectory: URL? = DeviceTrustStore.defaultDirectory
    ) {
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.edge = edge
        self.keyStore = keyStore
        let safeUser = String(userId.map { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" ? $0 : "_" })
        chainURL = chainDirectory?.appending(path: "\(safeUser).json")
        if let stored = keyStore.load(deviceId: deviceId) {
            keys = stored
        } else {
            keys = TrustKeys(sign: .init(), dh: .init())
            keyStore.save(keys, deviceId: deviceId)
        }
        if let chainURL, let data = try? Data(contentsOf: chainURL),
            let entries = try? JSONDecoder().decode([TrustEntry].self, from: data),
            let stored = try? TrustChain.verify(entries)
        {
            chain = stored
        }
        project()
    }

    static var defaultDirectory: URL? {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appending(path: "trust")
    }

    var fingerprint: String {
        keys.record(id: deviceId, name: deviceName).fingerprint
    }

    /// This phone's Noise static key.
    var localKey: Curve25519.KeyAgreement.PrivateKey { keys.dh }

    /// `deviceId`'s Noise key when it is in the group — and this phone is too:
    /// only a chain the phone belongs to was authenticated by pairing.
    func hostKey(for deviceId: String) -> Curve25519.KeyAgreement.PublicKey? {
        guard isPaired(in: chain), let member = chain.members[deviceId],
            let raw = TrustHex.decode(member.dhPub)
        else { return nil }
        return try? Curve25519.KeyAgreement.PublicKey(rawRepresentation: raw)
    }

    /// Sign a durable command's signing bytes (CommandSignature.swift) with
    /// this phone's identity key, as the `sig` field's hex; nil while the
    /// phone isn't paired. Only command bytes: never a trust entry.
    func signCommand(_ signingBytes: Data) -> String? {
        guard isPaired(in: chain), signingBytes.starts(with: CommandSigning.domain),
            let sig = try? keys.sign.signature(for: signingBytes)
        else { return nil }
        return TrustHex.encode(sig)
    }

    /// Whether a launch record `signer` signed counts: a valid signature by
    /// this phone or by a member with full control (crates/engine
    /// `trusts_record`). Only while the phone is paired.
    func trustsRecord(signer: String, signingBytes: Data, sig: String) -> Bool {
        guard isPaired(in: chain), signingBytes.starts(with: CommandSigning.domain),
            signer == deviceId || !chain.receiveOnly.contains(signer),
            let member = chain.members[signer],
            let raw = TrustHex.decode(member.signPub),
            let key = try? Curve25519.Signing.PublicKey(rawRepresentation: raw),
            let signature = TrustHex.decode(sig)
        else { return false }
        return key.isValidSignature(signature, for: signingBytes)
    }

    /// The group made this phone receive-only: it may lower a level,
    /// never raise one.
    var isReceiveOnly: Bool { chain.receiveOnly.contains(deviceId) }

    /// A member's name in the chain, for the encryption settings' device
    /// lines.
    func memberName(_ deviceId: String) -> String? { chain.members[deviceId]?.name }

    private func isPaired(in chain: TrustChain) -> Bool {
        chain.members[deviceId]?.dhPub == TrustHex.encode(keys.dh.publicKey.rawRepresentation)
    }

    private func project() {
        let paired = isPaired(in: chain)
        phase =
            paired
            ? .paired
            : !chain.entries.isEmpty
                ? .removed
                : groupExists ? .unpaired : .unknown
        members = paired ? chain.members.values.sorted { $0.name < $1.name } : []
        requirePaired = paired && chain.requirePaired
    }

    private func adopt(_ next: TrustChain) {
        chain = next
        groupExists = true
        conflict = false
        if let chainURL, let data = try? JSONEncoder().encode(next.entries) {
            try? FileManager.default.createDirectory(
                at: chainURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? data.write(to: chainURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        }
        project()
        onChainChange?()
    }

    /// Sync now, then every minute while the app runs — every 30 minutes
    /// while the registry session pushes chain heads, and at once when a
    /// pushed head differs from the phone's chain (TrustSyncPacer).
    func start() {
        guard syncTask == nil else { return }
        pacer = TrustSyncPacer(due: ContinuousClock.now)
        syncTask = Task { [weak self] in
            // The store is held only for each step, never across the wait.
            while !Task.isCancelled, let sleeper = await self?.syncStep() {
                await sleeper.value
            }
        }
    }

    /// Read the chain if it is due, then arm the wait for the next read; a
    /// registry signal cancels the wait to re-plan.
    private func syncStep() async -> Task<Void, Never> {
        if ContinuousClock.now >= pacer.due {
            let ok = await sync()
            pacer.synced(at: ContinuousClock.now, ok: ok)
        }
        let due = pacer.due
        let sleeper = Task { _ = try? await Task.sleep(until: due, clock: .continuous) }
        self.sleeper = sleeper
        return sleeper
    }

    // MARK: Registry session (chain-head pushes, T1)

    /// The registry session joined; until it reports a head it carries none.
    func registryJoined() { replan { $0.joined(at: $1) } }

    /// The registry session ended: read the chain within a minute.
    func registryLeft() { replan { $0.left(at: $1) } }

    /// The joined registry session reported the chain length.
    func registryHead(_ length: UInt64) {
        let local = UInt64(chain.entries.count)
        replan { $0.head(length, local: local, at: $1) }
    }

    private func replan(_ change: (inout TrustSyncPacer, ContinuousClock.Instant) -> Void) {
        change(&pacer, ContinuousClock.now)
        sleeper?.cancel()
    }

    func stop() {
        syncTask?.cancel()
        syncTask = nil
        sleeper?.cancel()
        sleeper = nil
        joinTask?.cancel()
        joinTask = nil
    }

    /// One chain read; `false` when the server could not be read.
    @discardableResult
    func sync() async -> Bool {
        do {
            let response = try await edge.chainResponse()
            let remote = response.entries
            if !chain.entries.isEmpty {
                switch try chain.compare(remote) {
                case .same, .behind:
                    // A server that lost entries is repaired by the desktops.
                    break
                case .ahead(let next):
                    adopt(next)
                }
            } else if let verified = try? TrustChain.verify(remote), isPaired(in: verified) {
                adopt(verified)
            } else {
                groupExists = !remote.isEmpty
                project()
            }
            if let e2eHead = response.e2eHead {
                onE2EHead?(e2eHead)
            }
            if error != nil, !joining { error = nil }
        } catch let refusal as TrustRefusal where refusal.reason == "diverged" {
            conflict = true
        } catch {
            if phase == .unknown { self.error = "Couldn't reach the server: \(error.localizedDescription)" }
            return false
        }
        return true
    }

    // MARK: Joining

    /// Ask to join with the code a paired desktop shows; the desktop approves.
    func join(code input: String) {
        guard let code = PairingCode(input) else {
            error = "That code isn't valid. It has 20 letters and digits, like ABCD-EFGH-JKMN-PQRS-TVWX."
            return
        }
        guard phase != .paired else {
            error = "This iPhone is already paired."
            return
        }
        joinTask?.cancel()
        error = nil
        joining = true
        joinTask = Task { [weak self] in
            guard let self else { return }
            do {
                try await self.runJoin(code)
            } catch is CancellationError {
            } catch {
                self.error = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
            }
            self.joining = false
            try? await self.edge.delete(mailbox: code.mailbox)
        }
    }

    func cancelJoin() {
        joinTask?.cancel()
        joinTask = nil
        joining = false
    }

    private struct JoinFailure: LocalizedError {
        let errorDescription: String?
        init(_ message: String) { errorDescription = message }
    }

    private struct JoinBody: Encodable {
        let device: TrustDevicePublic
        let mac: String
    }

    private struct WelcomeBody: Decodable {
        let seq: UInt64
        let entry: String
        let mac: String
    }

    private func runJoin(_ code: PairingCode) async throws {
        // Keys the group has seen before (this phone was removed) can't be
        // added again: make new ones.
        let seen = try await edge.chain()
        let current = keys.record(id: deviceId, name: deviceName)
        if seen.contains(where: { $0.device.signPub == current.signPub || $0.device.dhPub == current.dhPub }) {
            keys = TrustKeys(sign: .init(), dh: .init())
            keyStore.save(keys, deviceId: deviceId)
            chain = TrustChain()
            groupExists = true
            if let chainURL { try? FileManager.default.removeItem(at: chainURL) }
            project()
        }
        let me = keys.record(id: deviceId, name: deviceName)
        let body = try JSONEncoder().encode(JoinBody(device: me, mac: TrustHex.encode(code.joinMac(me))))
        try await edge.put(mailbox: code.mailbox, slot: "join", body: body)

        let clock = ContinuousClock()
        let deadline = clock.now + Self.joinTimeout
        var welcome: WelcomeBody?
        while welcome == nil {
            guard clock.now < deadline else {
                throw JoinFailure("No approval arrived. Show a new code on your Mac or PC.")
            }
            try await Task.sleep(for: Self.pollInterval)
            if let data = try? await edge.get(mailbox: code.mailbox, slot: "welcome") {
                welcome = try? JSONDecoder().decode(WelcomeBody.self, from: data)
            }
        }
        guard let welcome, let entryHash = TrustHex.decode(welcome.entry), let mac = TrustHex.decode(welcome.mac),
            PairingCode.same(code.welcomeMac(seq: welcome.seq, entry: entryHash, device: me), mac)
        else { throw JoinFailure("The approval failed verification. Pair again with a new code.") }
        let verified: TrustChain
        let response: TrustChainResponse
        do {
            response = try await edge.chainResponse()
            verified = try TrustChain.verify(response.entries)
        } catch let refusal as TrustRefusal {
            throw JoinFailure("The server's device list is invalid (\(refusal.reason)).")
        }
        // The welcome vouches for the log up to the entry adding this phone;
        // everything after it is signed by members.
        let index = Int(welcome.seq)
        guard index < verified.entries.count, verified.entries[index].hash == entryHash,
            verified.entries[index].kind == "add", verified.entries[index].device == me
        else { throw JoinFailure("The server's device list doesn't match the approval.") }
        guard isPaired(in: verified) else {
            throw JoinFailure("This iPhone was removed right after being added.")
        }
        adopt(verified)
        if let e2eHead = response.e2eHead {
            onE2EHead?(e2eHead)
        }
    }
}

extension DeviceTrustStore: E2ETrustSource {
    var trustEntries: [TrustEntry] { isPaired(in: chain) ? chain.entries : [] }
    var trustKeys: TrustKeys { keys }
    var isPairedMember: Bool { isPaired(in: chain) }
}
