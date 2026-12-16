// The phone's end-to-end key ring: the account keys it holds (Keychain
// `e2eKeys`, this device only), their sync with the TrustRoom
// (`/trust/e2e`), and what Account › Encryption shows and does — the iOS
// side of crates/engine/src/e2e/keyring.rs (docs/design/e2e-chats.md §3,
// §8.2, §11).
//
// The phone opens the envelope a desktop sealed to its chain key once it is
// paired, or unlocks with the recovery passphrase (Argon2id on the device).
// Like any full-control member it may set encryption up, change the
// passphrase, write the account's default for new chats and hand the key to
// members without an envelope (§3.5). It never rotates keys or writes the
// `auto` default: desktops do (§3.6, §8.2).

import CryptoKit
import Foundation
import Observation

// MARK: The TrustRoom's e2e routes

/// `E2eHead`: the newest AK version, the recovery and policy revisions
/// (0 = none) and `rev`, bumped by every accepted change.
struct E2EHead: Codable, Hashable, Sendable {
    var keys: UInt32
    var recoveryRev: UInt32
    var policyRev: UInt32
    var rev: UInt64
}

/// `GET /trust/e2e`.
struct E2ESnapshot: Codable, Sendable {
    var head: E2EHead
    var keys: [E2EAkRecord]
    var envelopes: [E2EKeyEnvelope]
    var recovery: E2ERecoveryRecord?
    var policy: E2EPolicyRecord?
    /// The Worker var `E2E_NEW_CHATS`: `off`, `manual` or `auto`.
    var newChats: String

    static let empty = E2ESnapshot(
        head: E2EHead(keys: 0, recoveryRev: 0, policyRev: 0, rev: 0), keys: [], envelopes: [], recovery: nil,
        policy: nil, newChats: "off")

    /// Anything but `manual` and `auto` reads as `off`.
    var switchValue: String { newChats == "manual" || newChats == "auto" ? newChats : "off" }
}

/// A compare-and-swap write's outcome.
enum E2ESwap: Equatable, Sendable {
    case done
    case conflict
}

enum E2EEdgeError: LocalizedError {
    case http(Int)
    /// 400 `{error:"invalid", reason}`.
    case invalid(String)

    var errorDescription: String? {
        switch self {
        case .http(let status): return "The server answered \(status)"
        case .invalid(let reason): return "The server refused the key records (\(reason))"
        }
    }
}

/// What the key ring needs from the TrustRoom; tests substitute an
/// in-memory one. `HTTPTrustEdge` (DeviceTrustStore.swift) is the real one.
protocol E2EEdge: Sendable {
    func e2e() async throws -> E2ESnapshot
    func postKey(expect: UInt32, key: E2EAkRecord, envelopes: [E2EKeyEnvelope]) async throws -> E2ESwap
    func putEnvelopes(_ envelopes: [E2EKeyEnvelope]) async throws
    func putRecovery(expectRev: UInt32, recovery: E2ERecoveryRecord, envelopes: [E2EKeyEnvelope]) async throws
        -> E2ESwap
    func putPolicy(expectRev: UInt32, policy: E2EPolicyRecord) async throws -> E2ESwap
}

// MARK: Where the phone stands in the device group

/// The device trust facts the key ring reads; DeviceTrustStore is the real
/// one.
@MainActor
protocol E2ETrustSource: AnyObject {
    var deviceId: String { get }
    /// The verified chain this phone holds (empty while it isn't paired).
    var trustEntries: [TrustEntry] { get }
    var trustKeys: TrustKeys { get }
    /// The chain lists this phone under its own key.
    var isPairedMember: Bool { get }
}

// MARK: Storage

/// Where the ring is kept. Injectable so tests don't touch the Keychain.
protocol E2EKeyStorage: Sendable {
    func load(userId: String) -> E2EKeyRing?
    func save(_ ring: E2EKeyRing, userId: String)
    func delete()
}

struct KeychainE2EKeyStorage: E2EKeyStorage {
    private struct Stored: Codable {
        let user: String
        let ring: String
    }

    static let key = "e2eKeys"

    func load(userId: String) -> E2EKeyRing? {
        guard let text = Keychain.load(key: Self.key),
            let stored = try? JSONDecoder().decode(Stored.self, from: Data(text.utf8)), stored.user == userId
        else { return nil }
        return try? E2EKeyRing(stored: Data(stored.ring.utf8))
    }

    func save(_ ring: E2EKeyRing, userId: String) {
        let stored = Stored(user: userId, ring: String(decoding: ring.stored, as: UTF8.self))
        guard let data = try? JSONEncoder().encode(stored) else { return }
        Keychain.save(String(decoding: data, as: UTF8.self), key: Self.key, thisDeviceOnly: true)
    }

    func delete() {
        Keychain.delete(key: Self.key)
    }
}

final class MemoryE2EKeyStorage: E2EKeyStorage, @unchecked Sendable {
    private let lock = NSLock()
    private var ring: (user: String, ring: E2EKeyRing)?

    init() {}

    func load(userId: String) -> E2EKeyRing? {
        lock.withLock { ring?.user == userId ? ring?.ring : nil }
    }

    func save(_ ring: E2EKeyRing, userId: String) {
        lock.withLock { self.ring = (userId, ring) }
    }

    func delete() {
        lock.withLock { ring = nil }
    }
}

// MARK: Row keys

/// The keys of one encrypted row this device holds.
struct E2ERowKeys: Equatable, Sendable {
    /// Every key that opens the row's content.
    var read: [E2EContentKey] = []
    /// The key new writes seal with: the newest of the row's keys, nil when
    /// this device can't open it.
    var write: E2EContentKey?

    static let none = E2ERowKeys()
}

/// The ring and what it opened, behind a lock: the registry replica and the
/// chat rooms read it from wherever they run (`keys` never waits on the
/// network). Readers union a row's keys with every key seen for it, so a
/// stale row can't take one away (§3.4).
final class E2EKeyCache: E2EFieldCache, @unchecked Sendable {
    private let lock = NSLock()
    private var held: E2EKeyRing
    /// "kind/id" → every key seen for the row, in order.
    private var seen: [String: [E2ERowKey]] = [:]
    /// "kind/id/keyId" → the key it unwrapped to.
    private var opened: [String: E2EContentKey] = [:]
    /// Sealed field values already opened: "kind/id/field/value" → JSON.
    private var fields: [String: Any] = [:]
    private static let fieldCap = 20_000

    init(ring: E2EKeyRing = E2EKeyRing()) {
        held = ring
    }

    var ring: E2EKeyRing { lock.withLock { held } }

    var holdsKey: Bool { lock.withLock { held.newest != nil } }

    /// Take in every version of `ring`; true when one was new.
    @discardableResult
    func merge(_ ring: E2EKeyRing) -> Bool {
        lock.withLock {
            var changed = false
            for key in ring.keys.values where held.keys[key.version] != key {
                held.insert(key)
                changed = true
            }
            return changed
        }
    }

    /// Sign-out: nothing of the account stays in memory.
    func clear() {
        lock.withLock {
            held = E2EKeyRing()
            seen = [:]
            opened = [:]
            fields = [:]
        }
    }

    func keys(kind: String, id: String, e2e: E2ERowE2e) -> E2ERowKeys {
        lock.withLock {
            let row = "\(kind)/\(id)"
            let keys = E2ERowE2e.union(seen[row] ?? [], e2e.keys)
            if keys.count != seen[row]?.count { seen[row] = keys }
            var read: [E2EContentKey] = []
            for key in keys {
                let slot = "\(row)/\(key.id)"
                if let open = opened[slot] {
                    read.append(open)
                    continue
                }
                let (got, refused) = E2ERowE2e.openKeys([key], ring: held, rowKind: kind, rowId: id)
                if let open = got.first {
                    opened[slot] = open
                    read.append(open)
                } else if let refusal = refused.first?.refusal, refusal != .unknownAccountKey {
                    roomLog.warning(
                        "e2e: a key of \(kind, privacy: .public) \(id, privacy: .public) didn't open: \(refusal.reason, privacy: .public)"
                    )
                }
            }
            let last = keys.last.flatMap { TrustHex.decode($0.id) }
            return E2ERowKeys(read: read, write: read.first { $0.id == last })
        }
    }

    /// The `e2e` field of a new encrypted row this device creates, its key
    /// kept; nil without an account key.
    func mint(kind: String, id: String, since: UInt64?) -> E2ERowE2e? {
        lock.withLock {
            guard let ak = held.newest, let minted = try? E2ERowE2e.mint(ak, rowKind: kind, rowId: id, since: since)
            else { return nil }
            let row = "\(kind)/\(id)"
            seen[row] = minted.field.keys
            opened["\(row)/\(TrustHex.encode(minted.key.id))"] = minted.key
            return minted.field
        }
    }

    func cachedField(_ slot: String) -> Any? {
        lock.withLock { fields[slot] }
    }

    func cacheField(_ slot: String, _ value: Any) {
        lock.withLock {
            if fields.count >= Self.fieldCap { fields = [:] }
            fields[slot] = value
        }
    }
}

// MARK: What Account › Encryption shows

struct E2EDeviceStatus: Equatable, Identifiable {
    enum State: String, Equatable {
        case canRead, waitingForKey, receiveOnly, olderCypher, notInGroup
    }

    var deviceId: String
    var name: String?
    var state: State
    var seenAt: UInt64?
    var blocksDefault: Bool
    var isSelf: Bool

    var id: String { deviceId }
}

struct E2EStatus: Equatable {
    enum Phase: Equatable {
        /// Not synced with the TrustRoom yet.
        case unknown
        /// This phone isn't in the device group: nothing to hold keys for.
        case unpaired
        /// No account key exists; `switchValue` says whether one may be made.
        case notSetUp
        /// The account has keys this phone doesn't hold yet.
        case waitingForKey
        /// This phone holds the newest key.
        case on
    }

    var phase: Phase = .unknown
    /// `E2E_NEW_CHATS`: `off`, `manual` or `auto`.
    var switchValue = "off"
    /// A full-control member: may set up, change the passphrase, write the
    /// default.
    var member = false
    var keyVersion: UInt32?
    var publishedVersion: UInt32 = 0
    var recoverySet = false
    var policy: E2EPolicyRecord?
    var readiness = E2EReadiness(ready: false, missing: [], blockers: [])
    var devices: [E2EDeviceStatus] = []
    var synced = false
    var error: String?

    var keyHeld: Bool { keyVersion != nil }
    /// The account's default for new chats is encrypted: the verified
    /// policy record this device holds says so (sticky, §3.10). The record
    /// decides, not the rollout switch or whether this device holds the key
    /// (cypher_proto::EncryptionState::default_encrypted).
    var newChatsEncrypted: Bool { policy?.newChats == "encrypted" }
    /// The write path is on (`manual` or `auto`).
    var writePath: Bool { switchValue != "off" }
}

// MARK: Sync pacer (T2, docs/design/do-cost.md)

/// When the phone reads `/trust/e2e` next (T2, docs/design/do-cost.md):
/// every 5 minutes when disconnected or on an older Worker that does not
/// carry E2E heads, or every 60 minutes while the joined registry session
/// carries `trust.e2e` heads; at once when a reported head's `rev` differs
/// from the last synced revision; within 5 minutes after the session ends,
/// unless a rejoin's head matches. The first sync always runs at startup so
/// the phone reads the server's `newChats` rollout switch and initial records.
struct E2ESyncPacer {
    static let resync: Duration = .seconds(5 * 60)
    static let safety: Duration = .seconds(60 * 60)

    typealias Instant = ContinuousClock.Instant

    private(set) var due: Instant
    /// The joined registry session has reported an E2E head.
    private(set) var carried = false
    private var lastSync: Instant?
    /// `head.rev` from the last successful `/trust/e2e` sync.
    private(set) var lastSyncedRev: UInt64?
    /// Latest `head.rev` reported by the registry or piggybacked on `/trust/chain`.
    private var observedRev: UInt64?

    init(due: Instant) { self.due = due }

    /// A `/trust/e2e` read finished. A failed one retries within `resync`
    /// even while heads are carried.
    mutating func synced(rev: UInt64?, at now: Instant, ok: Bool = true) {
        guard ok else {
            due = now + Self.resync
            return
        }
        lastSync = now
        lastSyncedRev = rev
        if let rev, let observedRev, observedRev > rev {
            due = now
        } else {
            if let rev { observedRev = rev }
            due = now + (carried ? Self.safety : Self.resync)
        }
    }

    mutating func joined(at now: Instant) { dropCarried(at: now) }

    mutating func left(at now: Instant) { dropCarried(at: now) }

    /// The joined registry session reported the TrustRoom's E2E head
    /// (`state.trust.e2e` or `trust.e2e`). Marks `carried = true`.
    mutating func registryHead(_ head: E2EHead, at now: Instant) {
        carried = true
        observeHead(head, at: now, extendToSafety: true)
    }

    /// `GET /trust/chain` piggybacked `e2eHead`: never flips `carried` to true
    /// (the registry socket may be disconnected), but still wakes immediately
    /// when `head.rev` differs from the last synced revision.
    mutating func chainHead(_ head: E2EHead, at now: Instant) {
        observeHead(head, at: now, extendToSafety: carried)
    }

    /// Schedule an immediate read (startup or trust chain change).
    mutating func wake(at now: Instant) {
        due = now
    }

    private mutating func observeHead(_ head: E2EHead, at now: Instant, extendToSafety: Bool) {
        observedRev = head.rev
        // Never delay the initial startup sync before the first read succeeds.
        guard let lastSync, let lastSyncedRev else { return }
        if head.rev != lastSyncedRev {
            due = now
        } else if extendToSafety {
            due = lastSync + Self.safety
        }
    }

    private mutating func dropCarried(at now: Instant) {
        carried = false
        due = min(due, now + Self.resync)
    }
}

// MARK: The ring

@MainActor
@Observable
final class E2EKeyring {
    static let resync: Duration = E2ESyncPacer.resync
    static let safety: Duration = E2ESyncPacer.safety

    private(set) var status = E2EStatus()
    /// An owner action (set up, unlock, change, the default) is running.
    private(set) var working = false

    @ObservationIgnored let cache: E2EKeyCache
    @ObservationIgnored let userId: String
    @ObservationIgnored private let edge: E2EEdge
    @ObservationIgnored private weak var source: (any E2ETrustSource)?
    @ObservationIgnored private let storage: E2EKeyStorage
    @ObservationIgnored private let stateURL: URL?
    @ObservationIgnored private var snapshot: E2ESnapshot?
    /// The newest verified policy this device has seen; sticky (§3.10).
    @ObservationIgnored private var policy: E2EPolicyRecord?
    /// Chats this device has seen encrypted (§3.10's downgrade check).
    @ObservationIgnored private(set) var seenEncrypted: Set<String> = []
    /// Suspect chats whose host confirmed, over Noise, they are plaintext.
    private(set) var confirmedPlain: Set<String> = []
    @ObservationIgnored private var lastError: String?
    @ObservationIgnored private var synced = false
    @ObservationIgnored private(set) var pacer = E2ESyncPacer(due: ContinuousClock.now)
    @ObservationIgnored private var loop: Task<Void, Never>?
    @ObservationIgnored private var sleeper: Task<Void, Never>?
    @ObservationIgnored private var inFlight: Task<Bool, Never>?
    /// The registry's `state.clients` (§8.2).
    @ObservationIgnored var clients: [E2EReadinessInput.Client] = [] {
        didSet { if clients != oldValue { project() } }
    }
    /// Told when the ring gained a version: rooms waiting for a key dial,
    /// sealed registry fields open.
    @ObservationIgnored var onKeysChanged: (() -> Void)?
    @ObservationIgnored var now: () -> UInt64 = { UInt64(max(0, nowMs())) }
    @ObservationIgnored var monotonicNow: () -> ContinuousClock.Instant = { ContinuousClock.now }

    init(
        userId: String, source: any E2ETrustSource, edge: E2EEdge,
        storage: E2EKeyStorage = KeychainE2EKeyStorage(), stateDirectory: URL? = DeviceTrustStore.defaultDirectory
    ) {
        self.userId = userId
        self.source = source
        self.edge = edge
        self.storage = storage
        cache = E2EKeyCache(ring: storage.load(userId: userId) ?? E2EKeyRing())
        let safeUser = String(userId.map { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" ? $0 : "_" })
        stateURL = stateDirectory?.appending(path: "\(safeUser)-e2e.json")
        loadState()
        project()
    }

    // MARK: Background sync

    /// Sync now, then every five minutes (or every 60 minutes while the joined
    /// registry session carries E2E heads), on every chain change and at once
    /// when a pushed or chain-piggybacked key head moves (E2ESyncPacer).
    func start() {
        guard loop == nil else { return }
        pacer.wake(at: monotonicNow())
        loop = Task { [weak self] in
            // The keyring is held only for each step, never across the wait.
            while !Task.isCancelled, let sleeper = await self?.syncStep() {
                await sleeper.value
            }
        }
    }

    private func syncStep() async -> Task<Void, Never> {
        if monotonicNow() >= pacer.due {
            _ = await sync()
        }
        let due = pacer.due
        let sleeper = Task { _ = try? await Task.sleep(until: due, clock: .continuous) }
        self.sleeper = sleeper
        return sleeper
    }

    func stop() {
        loop?.cancel()
        loop = nil
        sleeper?.cancel()
        sleeper = nil
    }

    /// The chain changed (paired, a member added or removed).
    func chainChanged() {
        project()
        replan { $0.wake(at: $1) }
    }

    /// The registry session joined; until it reports an E2E head it carries none.
    func registryJoined() { replan { $0.joined(at: $1) } }

    /// The registry session ended: fall back to the 5-minute resync cadence.
    func registryLeft() { replan { $0.left(at: $1) } }

    /// The joined registry session reported the TrustRoom's key head: skip
    /// `/trust/e2e` and pace at `safety` when unchanged, or wake at once when
    /// it moved.
    func registryHead(_ head: E2EHead) { replan { $0.registryHead(head, at: $1) } }

    /// `GET /trust/chain` piggybacked `e2eHead`: informs the pacer without
    /// treating the registry as carrying pushes; wakes immediately on mismatch.
    func chainHead(_ head: E2EHead) { replan { $0.chainHead(head, at: $1) } }

    private func replan(_ change: (inout E2ESyncPacer, ContinuousClock.Instant) -> Void) {
        change(&pacer, monotonicNow())
        sleeper?.cancel()
    }

    /// Sign-out: the ring leaves the Keychain and memory (§3.8).
    func forget() {
        stop()
        storage.delete()
        cache.clear()
        if let stateURL { try? FileManager.default.removeItem(at: stateURL) }
        snapshot = nil
        synced = false
        pacer = E2ESyncPacer(due: monotonicNow())
        policy = nil
        seenEncrypted = []
    }

    /// One read of `/trust/e2e`, then what this device owes the group;
    /// false when the server couldn't be read. One at a time.
    @discardableResult
    func sync() async -> Bool {
        if let inFlight { return await inFlight.value }
        let task = Task { await self.runSync() }
        inFlight = task
        let ok = await task.value
        inFlight = nil
        return ok
    }

    private func runSync() async -> Bool {
        do {
            var latestRev: UInt64?
            for _ in 0..<3 {
                let snapshot = try await edge.e2e()
                latestRev = snapshot.head.rev
                adopt(snapshot)
                guard try await act() else { break }
            }
            synced = true
            lastError = nil
            project()
            pacer.synced(rev: latestRev ?? snapshot?.head.rev, at: monotonicNow(), ok: true)
            return true
        } catch {
            lastError = Self.describe(error)
            project()
            pacer.synced(rev: nil, at: monotonicNow(), ok: false)
            return false
        }
    }

    // MARK: Reading the TrustRoom

    private func chainState() -> E2EChainState? {
        guard let source, source.isPairedMember else { return nil }
        return try? E2EChainState(entries: source.trustEntries)
    }

    /// The records that verify, oldest first; a gap or a bad record leaves
    /// the verified prefix (a device never trusts what it can't check).
    static func verifiedRecords(_ chain: E2EChainState, _ list: [E2EAkRecord]) -> E2EAkRecords {
        var prefix: [E2EAkRecord] = []
        for record in list.sorted(by: { $0.version < $1.version }) {
            if record.version == UInt32(prefix.count) { continue }  // a duplicate
            guard record.version == UInt32(prefix.count) + 1, (try? record.verify(chain)) != nil else { break }
            prefix.append(record)
        }
        return (try? E2EAkRecords(prefix, chain: chain)) ?? (try! E2EAkRecords([], chain: chain))
    }

    static func verifiedEnvelopes(_ chain: E2EChainState, _ records: E2EAkRecords, _ list: [E2EKeyEnvelope])
        -> [E2EKeyEnvelope]
    {
        list.filter { envelope in
            guard let record = records.records[envelope.version] else { return false }
            return (try? envelope.verify(chain, record: record)) != nil
        }
    }

    /// Take in a fetched snapshot: open the envelope sealed to this phone
    /// when the ring lacks the newest version, keep the newest policy.
    private func adopt(_ fetched: E2ESnapshot) {
        snapshot = fetched
        guard let chain = chainState(), let source else {
            project()
            return
        }
        let records = Self.verifiedRecords(chain, fetched.keys)
        if let newest = records.newest, cache.ring.keys[newest.version] == nil {
            do {
                let ring = try E2EKeyRing.unlock(
                    to: source.deviceId, secret: source.trustKeys.dh, chain: chain, records: records,
                    envelopes: fetched.envelopes)
                keep(ring)
                roomLog.info("e2e: account key v\(newest.version) received")
            } catch {
                // Waiting for a member (or the passphrase) to share it.
            }
        }
        let verifiedPolicy = fetched.policy.flatMap { (try? $0.verify(chain)) != nil ? $0 : nil }
        let next = E2EPolicyRecord.newest(held: policy, fetched: verifiedPolicy)
        if next != policy {
            policy = next
            saveState()
        }
        project()
    }

    private func keep(_ ring: E2EKeyRing) {
        guard cache.merge(ring) else { return }
        storage.save(cache.ring, userId: userId)
        onKeysChanged?()
    }

    /// Hand the newest key to full-control members without an envelope for
    /// it (§3.5); true when it wrote.
    private func act() async throws -> Bool {
        guard let chain = chainState(), let source, let snapshot, isFullControl(chain) else { return false }
        let records = Self.verifiedRecords(chain, snapshot.keys)
        guard let newest = records.newest, let ak = cache.ring.keys[newest.version] else { return false }
        let envelopes = Self.verifiedEnvelopes(chain, records, snapshot.envelopes)
        let due = e2eEnvelopesDue(chain: chain, version: newest.version, envelopes: envelopes)
        guard !due.isEmpty else { return false }
        let at = now()
        let sealed = try due.map { member in
            try E2EKeyEnvelope.seal(
                ak, to: member.id, toKey: try Self.hex(member.dhPub), writerId: source.deviceId,
                sign: source.trustKeys.sign, at: at)
        }
        roomLog.info("e2e: handing the account key to \(sealed.count) member(s)")
        try await edge.putEnvelopes(sealed)
        return true
    }

    private func isFullControl(_ chain: E2EChainState) -> Bool {
        guard let source else { return false }
        return chain.fullControl(at: chain.length, source.deviceId) != nil
    }

    private static func hex(_ text: String) throws -> Data {
        guard let data = TrustHex.decode(text), data.count == 32 else { throw E2ERefusal.malformed }
        return data
    }

    // MARK: What the owner does

    struct Failure: LocalizedError, Equatable {
        let errorDescription: String?
        init(_ message: String) { errorDescription = message }
    }

    /// Turn on encryption: AK v1 if none exists, sealed to every
    /// full-control member, then the recovery record with its envelope.
    func setUp(passphrase: String) async throws {
        try await perform("set up") {
            let snapshot = try await self.fetch()
            let chain = try self.requireFullControl()
            guard snapshot.switchValue != "off" else { throw Failure("Encryption isn't available on this server yet.") }
            _ = try Self.validate(passphrase)
            let records = Self.verifiedRecords(chain, snapshot.keys)
            if records.records.isEmpty {
                guard let source = self.source else { throw Failure("Pair this iPhone first.") }
                let ak = E2EAccountKey(version: 1, key: E2EBytes.random(32))
                let at = self.now()
                let record = try E2EAkRecord.mint(
                    ak, prev: nil, chainSeq: chain.length, by: source.deviceId, sign: source.trustKeys.sign, at: at)
                let envelopes = try e2eEnvelopesDue(chain: chain, version: 1, envelopes: []).map { member in
                    try E2EKeyEnvelope.seal(
                        ak, to: member.id, toKey: try Self.hex(member.dhPub), writerId: source.deviceId,
                        sign: source.trustKeys.sign, at: at)
                }
                guard try await self.edge.postKey(expect: 0, key: record, envelopes: envelopes) == .done else {
                    throw Failure("Another device turned on encryption at the same time. Try again.")
                }
                var ring = E2EKeyRing()
                ring.insert(ak)
                self.keep(ring)
            } else if records.newest.map({ self.cache.ring.keys[$0.version] == nil }) ?? true {
                throw Failure(
                    "Encryption is already on. Unlock it with your recovery passphrase, or approve this iPhone on your desktop."
                )
            }
            try await self.writeRecovery(passphrase, currentRev: snapshot.recovery?.rev ?? 0)
        }
    }

    /// A new recovery record (fresh salt and key pair) and its envelope for
    /// the newest key. Holding the key is the authority: the old passphrase
    /// isn't needed.
    func changePassphrase(_ passphrase: String) async throws {
        try await perform("change the passphrase") {
            let snapshot = try await self.fetch()
            _ = try self.requireFullControl()
            guard self.cache.holdsKey else { throw Failure("This iPhone doesn't hold the key.") }
            _ = try Self.validate(passphrase)
            try await self.writeRecovery(passphrase, currentRev: snapshot.recovery?.rev ?? 0)
        }
    }

    /// Unlock with the recovery passphrase: Argon2id here, then the newest
    /// `recovery` envelope and the ring. A member then writes its own
    /// envelope (the next sync), so the passphrase is needed once.
    func unlock(passphrase: String) async throws {
        try await perform("unlock") {
            let snapshot = try await self.fetch()
            guard let chain = self.chainState() else { throw Failure("Pair this iPhone first.") }
            guard let record = snapshot.recovery else {
                throw Failure("No recovery passphrase is set for this account.")
            }
            do {
                try record.verify(chain)
            } catch let refusal as E2ERefusal {
                throw Failure("The recovery record can't be trusted (\(refusal.reason)).")
            }
            let secret = try await Self.derive(record, passphrase)
            let records = Self.verifiedRecords(chain, snapshot.keys)
            do {
                self.keep(
                    try E2EKeyRing.unlock(
                        to: E2EKeyEnvelope.recovery, secret: secret, chain: chain, records: records,
                        envelopes: snapshot.envelopes))
            } catch let refusal as E2ERefusal {
                throw Failure(Self.text(refusal))
            }
        }
    }

    /// Whether `passphrase` is the account's recovery passphrase (Settings
    /// › Check): nothing is written.
    func check(passphrase: String) async throws -> Bool {
        let snapshot = try await fetch()
        guard let record = snapshot.recovery else { throw Failure("No recovery passphrase is set for this account.") }
        do {
            _ = try await Self.derive(record, passphrase)
            return true
        } catch let failure as Failure where failure == Failure(Self.text(.wrongPassphrase)) {
            return false
        }
    }

    /// Settings › Encrypt new chats, or back to plaintext (§15 Q8): a new
    /// signed policy record.
    func setNewChatsEncrypted(_ encrypted: Bool) async throws {
        try await perform("change the default") {
            let snapshot = try await self.fetch()
            _ = try self.requireFullControl()
            if encrypted, snapshot.switchValue == "off" {
                throw Failure("Encryption isn't available on this server yet.")
            }
            if encrypted, !self.cache.holdsKey { throw Failure("Turn on encryption first.") }
            guard let source = self.source else { throw Failure("Pair this iPhone first.") }
            let rev = max(self.policy?.rev ?? 0, snapshot.policy?.rev ?? 0)
            let at = self.now()
            let record = try E2EPolicyRecord.create(
                newChats: encrypted ? "encrypted" : "plain", rev: rev + 1, since: at, by: source.deviceId,
                sign: source.trustKeys.sign, at: at)
            guard try await self.edge.putPolicy(expectRev: rev, policy: record) == .done else {
                throw Failure("The setting changed on another device. Try again.")
            }
            self.policy = record
            self.saveState()
        }
    }

    private func perform(_ what: String, _ body: () async throws -> Void) async throws {
        working = true
        defer { working = false }
        do {
            try await body()
        } catch {
            roomLog.error("e2e: couldn't \(what, privacy: .public): \(Self.describe(error), privacy: .public)")
            await sync()
            throw Failure(Self.describe(error))
        }
        await sync()
    }

    private func fetch() async throws -> E2ESnapshot {
        let snapshot = try await edge.e2e()
        adopt(snapshot)
        return snapshot
    }

    private func requireFullControl() throws -> E2EChainState {
        guard let chain = chainState() else { throw Failure("Pair this iPhone first.") }
        guard isFullControl(chain) else {
            throw Failure("Only a device with full control in your device group can do this.")
        }
        return chain
    }

    private func writeRecovery(_ passphrase: String, currentRev: UInt32) async throws {
        guard let source, let ak = cache.ring.newest else { throw Failure("This iPhone doesn't hold the key.") }
        let deviceId = source.deviceId
        let sign = source.trustKeys.sign
        let at = now()
        let rev = currentRev + 1
        let (record, key) = try await Task.detached(priority: .userInitiated) {
            try E2ERecoveryRecord.create(passphrase, rev: rev, writerId: deviceId, sign: sign, at: at)
        }.value
        let envelope = try E2EKeyEnvelope.seal(
            ak, to: E2EKeyEnvelope.recovery, toKey: key.publicKey.rawRepresentation, writerId: deviceId, sign: sign,
            at: at)
        guard try await edge.putRecovery(expectRev: currentRev, recovery: record, envelopes: [envelope]) == .done else {
            throw Failure("The recovery passphrase was changed on another device. Try again.")
        }
    }

    /// Argon2id then HKDF, off the main actor (about a second).
    private static func derive(_ record: E2ERecoveryRecord, _ passphrase: String) async throws
        -> Curve25519.KeyAgreement.PrivateKey
    {
        do {
            return try await Task.detached(priority: .userInitiated) { try record.unlock(passphrase) }.value
        } catch let refusal as E2ERefusal {
            throw Failure(text(refusal))
        }
    }

    private static func validate(_ passphrase: String) throws -> String {
        do {
            return try E2ERecovery.validate(passphrase)
        } catch let refusal as E2ERefusal {
            throw Failure(text(refusal))
        }
    }

    /// The owner-facing sentence for a refusal (`refusal_text`).
    static func text(_ refusal: E2ERefusal) -> String {
        switch refusal {
        case .wrongPassphrase: return "That passphrase doesn't open your keys."
        case .passphraseTooShort: return "Use at least \(E2ERecovery.minimumCharacters) characters."
        case .badKdfParams: return "The recovery record uses settings this iPhone can't use."
        case .noEnvelope, .envelopeOpenFailed: return "No key for this iPhone yet."
        case .unknownAccountKey: return "This iPhone doesn't hold the key."
        case .signerNotMember, .signerReceiveOnly: return "Only a device with full control can do this."
        default: return "The key records couldn't be verified."
        }
    }

    private static func describe(_ error: Error) -> String {
        if let refusal = error as? E2ERefusal { return text(refusal) }
        return (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }

    // MARK: Chats

    /// The policy record this device holds (sticky).
    var newChatsEncrypted: Bool { policy?.newChats == "encrypted" }

    /// `deviceId` holds an envelope for the newest version under its current
    /// chain key: it can host encrypted chats (§10.2).
    func deviceCanRead(_ deviceId: String) -> Bool {
        guard let chain = chainState(), let snapshot else { return false }
        if deviceId == source?.deviceId { return cache.holdsKey }
        let records = Self.verifiedRecords(chain, snapshot.keys)
        guard let newest = records.newest, let member = chain.chain.members[deviceId] else { return false }
        return Self.verifiedEnvelopes(chain, records, snapshot.envelopes).contains {
            $0.version == newest.version && $0.isFor(member.id, dhPub: member.dhPub)
        }
    }

    /// Whether a new chat on `host` can be encrypted at all: the write path
    /// is on, this phone holds the key and the host can read.
    func canEncryptNewChat(on host: String) -> Bool {
        status.writePath && cache.holdsKey && deviceCanRead(host)
    }

    /// The `e2e` field a new chat on `host` starts with, or nil for a
    /// plaintext one: encrypted by the request, else by the policy, and only
    /// when it can be (`canEncryptNewChat`). The phone creates the row, so
    /// it mints the chat key (as a desktop does for a chat it creates on
    /// another host).
    func newChat(_ chatId: String, on host: String, requested: Bool?) -> E2ERowE2e? {
        guard requested ?? newChatsEncrypted, canEncryptNewChat(on: host) else { return nil }
        let field = cache.mint(kind: "chats", id: chatId, since: now())
        if field != nil { noteEncrypted([chatId]) }
        return field
    }

    /// Remember chats seen encrypted: one that later comes without `e2e` is
    /// suspect (§3.10).
    func noteEncrypted(_ chatIds: [String]) {
        let fresh = chatIds.filter { !seenEncrypted.contains($0) }
        guard !fresh.isEmpty else { return }
        seenEncrypted.formUnion(fresh)
        saveState()
    }

    /// §3.10: a chat without `e2e` that this device has seen encrypted, or
    /// created after the account went encrypted, is suspect until its host
    /// confirms it.
    func downgradeSuspect(_ chat: Chat) -> Bool {
        !confirmedPlain.contains(chat.id)
            && E2EPolicyRecord.downgradeSuspect(
                policy: policy, chatCreatedAt: UInt64(max(0, chat.createdAt)), chatHasE2E: chat.e2e != nil,
                seenEncrypted: seenEncrypted.contains(chat.id))
    }

    /// The host said, over Noise, the chat is plaintext.
    func confirmPlain(_ chatId: String) {
        confirmedPlain.insert(chatId)
    }

    // MARK: Projection

    private func project() {
        var next = E2EStatus()
        next.synced = synced
        next.error = lastError
        next.keyVersion = cache.ring.newest?.version
        next.policy = policy
        guard let snapshot else {
            next.phase = source?.isPairedMember == false ? .unpaired : .unknown
            if status != next { status = next }
            return
        }
        next.switchValue = snapshot.switchValue
        guard let chain = chainState() else {
            next.phase = .unpaired
            if status != next { status = next }
            return
        }
        next.member = isFullControl(chain)
        let records = Self.verifiedRecords(chain, snapshot.keys)
        let envelopes = Self.verifiedEnvelopes(chain, records, snapshot.envelopes)
        let newest = records.newest?.version
        next.publishedVersion = newest ?? 0
        next.recoverySet = snapshot.recovery.map { (try? $0.verify(chain)) != nil } ?? false
        if newest == nil {
            next.phase = .notSetUp
        } else if let newest, cache.ring.keys[newest] != nil {
            next.phase = .on
        } else {
            next.phase = .waitingForKey
        }
        let members = chain.chain.members.values.map {
            E2EReadinessInput.Member(id: $0.id, dhPub: $0.dhPub, receiveOnly: chain.chain.receiveOnly.contains($0.id))
        }
        let input = E2EReadinessInput(
            switch: snapshot.switchValue, newestVersion: newest, recovery: next.recoverySet, members: members,
            removed: clients.map(\.device).filter { chain.chain.removed.contains($0) },
            envelopes: envelopes.map { .init(to: $0.to, toKey: $0.toKey, version: $0.version) }, clients: clients,
            now: now())
        next.readiness = E2EReadiness.of(input)
        let seen = Dictionary(clients.map { ($0.device, $0.at) }, uniquingKeysWith: max)
        let holds = { (member: TrustDevicePublic) in
            newest.map { v in envelopes.contains { $0.version == v && $0.isFor(member.id, dhPub: member.dhPub) } }
                ?? false
        }
        var devices = chain.chain.members.values.sorted { $0.name < $1.name }.map { member in
            E2EDeviceStatus(
                deviceId: member.id, name: member.name,
                state: holds(member)
                    ? .canRead : chain.chain.receiveOnly.contains(member.id) ? .receiveOnly : .waitingForKey,
                seenAt: seen[member.id], blocksDefault: next.readiness.blockers.contains { $0.device == member.id },
                isSelf: member.id == source?.deviceId)
        }
        for blocker in next.readiness.blockers where !devices.contains(where: { $0.deviceId == blocker.device }) {
            devices.append(
                E2EDeviceStatus(
                    deviceId: blocker.device, name: nil,
                    state: blocker.reason == "olderCypher"
                        ? .olderCypher : blocker.reason == "notInGroup" ? .notInGroup : .waitingForKey,
                    seenAt: blocker.seenAt, blocksDefault: true, isSelf: false))
        }
        next.devices = devices
        if status != next { status = next }
    }

    // MARK: Persistence (the sticky policy and the chats seen encrypted)

    private struct Saved: Codable {
        var policy: E2EPolicyRecord?
        var seenEncrypted: [String]
    }

    private func loadState() {
        guard let stateURL, let data = try? Data(contentsOf: stateURL),
            let saved = try? JSONDecoder().decode(Saved.self, from: data)
        else { return }
        policy = saved.policy
        seenEncrypted = Set(saved.seenEncrypted)
    }

    private func saveState() {
        guard let stateURL,
            let data = try? JSONEncoder().encode(Saved(policy: policy, seenEncrypted: seenEncrypted.sorted()))
        else { return }
        try? FileManager.default.createDirectory(
            at: stateURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: stateURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }
}
