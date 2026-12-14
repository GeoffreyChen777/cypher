// Registry merge core + client-side doc — the Swift mirror of
// apps/edge/src/registry/registry-core.ts (pure op/row semantics) and
// crates/doc/src/registry.rs (RegistryDoc: authoritative rows + pending
// overlay). See docs/design/registry-sync.md.
//
// The registry stores CURRENT STATE ONLY: a row is a bag of fields, each
// field carries the HLC of its last write, and a write applies iff its clock
// beats the stored one. All three languages run the shared vectors in
// protocol/vectors/registry-core-v1.json; change them together
// (protocol/README.md).

import Foundation

// MARK: - JSON field values

/// A JSON value that distinguishes explicit `null` from an absent key: op
/// `set` maps use `null` to DELETE a field (still a clocked write), so the
/// JSON layer must carry null through encode/decode losslessly.
enum JSONValue: Hashable, Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])
}

extension JSONValue: Codable {
    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() {
            self = .null
        } else if let b = try? c.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? c.decode(Int64.self) {
            self = .int(i)
        } else if let d = try? c.decode(Double.self) {
            self = .double(d)
        } else if let s = try? c.decode(String.self) {
            self = .string(s)
        } else if let a = try? c.decode([JSONValue].self) {
            self = .array(a)
        } else if let o = try? c.decode([String: JSONValue].self) {
            self = .object(o)
        } else {
            throw DecodingError.dataCorruptedError(in: c, debugDescription: "not a JSON value")
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let v): try c.encode(v)
        case .int(let v): try c.encode(v)
        case .double(let v): try c.encode(v)
        case .string(let v): try c.encode(v)
        case .array(let v): try c.encode(v)
        case .object(let v): try c.encode(v)
        }
    }
}

extension JSONValue {
    var stringValue: String? {
        if case .string(let v) = self { return v }
        return nil
    }

    var boolValue: Bool? {
        if case .bool(let v) = self { return v }
        return nil
    }

    var int64Value: Int64? {
        switch self {
        case .int(let v): return v
        case .double(let v): return Int64(v)
        default: return nil
        }
    }

    var objectValue: [String: JSONValue]? {
        if case .object(let v) = self { return v }
        return nil
    }

    var isNull: Bool { self == .null }

    /// Bridge an Encodable (e.g. ChatConfig) into a field value.
    init?<T: Encodable>(encodable: T) {
        guard let data = try? JSONEncoder().encode(encodable),
            let value = try? JSONDecoder().decode(JSONValue.self, from: data)
        else { return nil }
        self = value
    }

    /// The value as `JSONSerialization` gives it (E2EFields works on those).
    var any: Any {
        switch self {
        case .null: return NSNull()
        case .bool(let v): return NSNumber(value: v)
        case .int(let v): return NSNumber(value: v)
        case .double(let v): return NSNumber(value: v)
        case .string(let v): return v
        case .array(let v): return v.map(\.any)
        case .object(let v): return v.mapValues(\.any)
        }
    }

    /// A `JSONSerialization` value as a field value.
    init(any: Any) {
        switch any {
        case let v as String: self = .string(v)
        case let v as NSNumber:
            if CFGetTypeID(v) == CFBooleanGetTypeID() {
                self = .bool(v.boolValue)
            } else if CFNumberIsFloatType(v) {
                self = .double(v.doubleValue)
            } else {
                self = .int(v.int64Value)
            }
        case let v as [Any]: self = .array(v.map(JSONValue.init(any:)))
        case let v as [String: Any]: self = .object(v.mapValues(JSONValue.init(any:)))
        default: self = .null
        }
    }

    /// A row's `e2e` field (§3.4); nil when absent, null or unreadable (the
    /// row then reads as plaintext).
    var e2e: E2ERowE2e? {
        guard case .object(let o) = self, let v = o["v"]?.int64Value, let state = o["state"]?.stringValue,
            case .array(let list)? = o["keys"]
        else { return nil }
        var keys: [E2ERowKey] = []
        for item in list {
            guard case .object(let k) = item, let id = k["id"]?.stringValue, let ak = k["ak"]?.int64Value,
                let wrap = k["wrap"]?.stringValue, let version = UInt32(exactly: ak)
            else { return nil }
            keys.append(E2ERowKey(id: id, ak: version, wrap: wrap))
        }
        return E2ERowE2e(
            v: Int(v), state: state, keys: keys, since: o["since"]?.int64Value.flatMap(UInt64.init(exactly:)))
    }
}

// MARK: - HLC

/// Hybrid-logical-clock string: `{ms:013}-{counter:06}-{device}`. Fixed-width
/// zero padding makes lexicographic order = (ms, counter, device) order, and
/// the device suffix makes it total — two distinct writers can never tie.
typealias Hlc = String

func encodeHlc(ms: Int64, counter: UInt32, device: String) -> Hlc {
    func pad(_ n: some BinaryInteger, _ width: Int) -> String {
        let s = String(n)
        return s.count >= width ? s : String(repeating: "0", count: width - s.count) + s
    }
    return "\(pad(ms, 13))-\(pad(counter, 6))-\(device)"
}

/// `a` strictly newer than `b` (nil = never written, loses to any).
func hlcNewer(_ a: Hlc, _ b: Hlc?) -> Bool {
    guard let b else { return true }
    return a > b
}

/// Monotonic HLC source: never emits the same or an earlier clock twice, even
/// across a wall-clock regression or restart (state persists with the doc).
struct HlcClock: Codable, Hashable, Sendable {
    var lastMs: Int64 = 0
    var counter: UInt32 = 0

    mutating func next(nowMs: Int64, device: String) -> Hlc {
        if nowMs > lastMs {
            lastMs = nowMs
            counter = 0
        } else {
            counter += 1
            if counter > 999_999 {
                lastMs += 1
                counter = 0
            }
        }
        return encodeHlc(ms: lastMs, counter: counter, device: device)
    }
}

// MARK: - Rows and ops (wire-compatible with apps/edge/src/registry/registry-core.ts)

struct RegistryRow: Hashable, Codable, Sendable {
    var kind: String
    var id: String
    /// Server seq of the batch that last touched this row (0 locally).
    var seq: UInt64
    var deleted: Bool
    /// Tombstone clock — an upsert newer than this revives the row.
    var delHlc: Hlc?
    var fields: [String: JSONValue]
    /// Per-field last-write clocks.
    var clocks: [String: Hlc]
}

enum RegistryOpType: String, Codable, Sendable {
    /// Creates, and revives tombstones when newer.
    case upsert
    /// Never creates or revives ("never invent rows").
    case update
    /// Tombstones when causally newer than the row.
    case delete
}

struct RegistryOp: Hashable, Codable, Sendable {
    var kind: String
    var id: String
    var op: RegistryOpType
    /// Field writes; `.null` deletes the field (still a clocked write).
    /// Absent for deletes.
    var set: [String: JSONValue]?
    /// Clock for every write in `set` without an entry in `clocks`.
    var hlc: Hlc
    /// Per-field clock overrides — re-seed pushes carry a row's ORIGINAL
    /// clocks so recovery never coarsens causality.
    var clocks: [String: Hlc]?
}

// MARK: - Merge (mirrors applyOp in registry-core.ts exactly)

struct RegistryApplyResult {
    /// nil only for an `update` op on a missing row (nothing to store).
    var row: RegistryRow?
    var changed: Bool
}

/// Row kinds whose tombstone is final (`finalTombstones` in
/// protocol/vectors/registry-core-v1.json; `FINAL_TOMBSTONE_KINDS` in the Rust
/// and TypeScript mirrors): a deleted chat and its session row stay deleted.
/// Their ids are never reused, so an upsert after the delete comes from a
/// writer that hadn't heard of it (docs/design/cloud-delete.md
/// "Tombstone-then-revive"). A delete of such a row wins whatever the clocks
/// say, and nothing revives it.
let finalTombstoneKinds = ["chats", "sessions"]

func tombstoneIsFinal(_ kind: String) -> Bool { finalTombstoneKinds.contains(kind) }

/// Apply one op to a row (absent = nil). Pure; returns the (possibly new) row
/// and whether anything changed. Callers stamp `row.seq` on change.
///
/// Rules (docs/design/registry-sync.md):
/// - field write applies iff clock > stored clock for that field;
/// - `update` never creates or revives a row ("never invent rows");
/// - `upsert` creates, and revives a tombstone iff newer than `delHlc`;
/// - `delete` tombstones iff newer than `delHlc`, clearing fields/clocks;
/// - a kind whose tombstone is final (`finalTombstoneKinds`): `delete`
///   tombstones a live row whatever its clocks, and nothing revives it;
/// - re-applying any op is a no-op (strict `>`), so re-pushes are idempotent.
func applyOp(_ row: RegistryRow?, _ op: RegistryOp) -> RegistryApplyResult {
    func clockFor(_ field: String) -> Hlc { op.clocks?[field] ?? op.hlc }
    let finalTombstone = tombstoneIsFinal(op.kind)

    if op.op == .delete {
        guard var gone = row else {
            // Tombstone-on-missing guards against a late create racing the delete.
            return RegistryApplyResult(
                row: RegistryRow(
                    kind: op.kind, id: op.id, seq: 0, deleted: true,
                    delHlc: op.hlc, fields: [:], clocks: [:]),
                changed: true)
        }
        let beats =
            gone.deleted ? hlcNewer(op.hlc, gone.delHlc) : finalTombstone || hlcNewer(op.hlc, maxClock(gone))
        guard beats else { return RegistryApplyResult(row: row, changed: false) }
        gone.deleted = true
        gone.delHlc = op.hlc
        gone.fields = [:]
        gone.clocks = [:]
        return RegistryApplyResult(row: gone, changed: true)
    }

    var base: RegistryRow
    if let row {
        if row.deleted {
            if finalTombstone || op.op == .update { return RegistryApplyResult(row: row, changed: false) }
            if !hlcNewer(op.hlc, row.delHlc) { return RegistryApplyResult(row: row, changed: false) }
            // Revival: the tombstone loses wholesale; the upsert's fields are the row.
            base = RegistryRow(
                kind: row.kind, id: row.id, seq: row.seq, deleted: false,
                delHlc: row.delHlc, fields: [:], clocks: [:])
        } else {
            base = row
        }
    } else {
        if op.op == .update { return RegistryApplyResult(row: nil, changed: false) }
        base = RegistryRow(
            kind: op.kind, id: op.id, seq: 0, deleted: false,
            delHlc: nil, fields: [:], clocks: [:])
    }

    var changed = row == nil || (row?.deleted == true && !base.deleted)
    for (key, value) in op.set ?? [:] {
        let clock = clockFor(key)
        guard hlcNewer(clock, base.clocks[key]) else { continue }
        if value.isNull {
            base.fields.removeValue(forKey: key)
        } else {
            base.fields[key] = value
        }
        base.clocks[key] = clock
        changed = true
    }
    guard changed else { return RegistryApplyResult(row: base, changed: false) }
    base.deleted = false
    return RegistryApplyResult(row: base, changed: true)
}

/// The newest clock anywhere on a live row (delete-vs-live comparison base):
/// a delete only wins over a row it is causally newer than.
func maxClock(_ row: RegistryRow) -> Hlc? {
    var max = row.delHlc
    for clock in row.clocks.values where max == nil || clock > max! {
        max = clock
    }
    return max
}

/// A row as a re-seed op (server-behind-client recovery): one upsert carrying
/// the row's ORIGINAL per-field clocks, or a delete for tombstones.
func rowToSeedOp(_ row: RegistryRow) -> RegistryOp {
    if row.deleted {
        return RegistryOp(
            kind: row.kind, id: row.id, op: .delete, set: nil,
            hlc: row.delHlc ?? encodeHlc(ms: 0, counter: 0, device: "seed"),
            clocks: nil)
    }
    return RegistryOp(
        kind: row.kind, id: row.id, op: .upsert, set: row.fields,
        hlc: maxClock(row) ?? encodeHlc(ms: 0, counter: 0, device: "seed"),
        clocks: row.clocks)
}

// MARK: - Pending batches

struct RegistryPendingBatch: Hashable, Codable, Sendable {
    var batch: String
    var ops: [RegistryOp]
    /// True while the batch is in flight on the CURRENT connection (cleared
    /// on disconnect so reconnects re-push). Never persisted — a restart
    /// implies a fresh connection.
    var inFlight = false

    private enum CodingKeys: String, CodingKey {
        case batch, ops
    }
}

// MARK: - The doc (mirrors crates/doc/src/registry.rs RegistryDoc)

/// What `applyState` decided about a `state` frame.
enum RegistryStateOutcome: Equatable {
    /// Delta applied over existing authoritative rows.
    case delta
    /// Full state replaced local authoritative rows.
    case replaced
    /// The server is BEHIND this client (wiped/reset storage): local rows were
    /// kept and re-seed batches were enqueued. The caller must push pending.
    case reseeded
}

/// The local registry replica: authoritative rows (server truth, replaced
/// wholesale by state/rows frames — clients never re-merge server rows) plus
/// a pending op-batch queue (local writes not yet acked, replayed over the
/// authoritative rows for every read). Pure data, no I/O — WorkspaceStore
/// drives it on the main actor; unit tests drive it directly.
final class RegistryDoc {
    /// Ops per push batch cap is 500 server-side; seeds chunk under it.
    static let seedChunkOps = 400

    let deviceId: String
    /// kind → id → row (server truth).
    private(set) var authoritative: [String: [String: RegistryRow]] = [:]
    private(set) var serverSeq: UInt64 = 0
    private(set) var gcFloor: UInt64 = 0
    private(set) var clock = HlcClock()
    private(set) var pending: [RegistryPendingBatch] = []
    /// Bumped on every mutation (local or applied) — feeds save debounces.
    private(set) var generation: UInt64 = 0
    /// Bumped per kind whenever that kind's overlay rows may have changed,
    /// so a projection can skip the kinds that didn't (the workspace records
    /// in `WorkspaceStore.project()`).
    private var kindGenerations: [String: UInt64] = [:]

    /// Seals on write and unseals on read (docs/design/e2e-chats.md §6.1),
    /// with the keys this device holds. Not persisted; nil: every row passes
    /// through as stored, and an encrypted row's sealed fields show their
    /// stand-ins.
    var sealer: E2EKeyCache?

    /// A row a sealed value waits on.
    struct HeldRow: Hashable {
        let kind: String
        let id: String
    }

    /// A sealed field's value this device couldn't seal (no write key for
    /// its row yet), and the field's clock on the row when it was held:
    /// another device's newer write of the field wins over it.
    struct HeldValue {
        let value: JSONValue
        let clock: Hlc?
    }

    /// Values waiting for a key ([`sealedForWrite`], written by
    /// [`writeHeld`]). Not persisted, as on the desktop.
    private(set) var held: [HeldRow: [String: HeldValue]] = [:]

    init(deviceId: String) {
        self.deviceId = deviceId
    }

    /// Sync cursor: the last server seq this replica has fully applied.
    var cursor: UInt64 { serverSeq }

    /// Changes whenever rows of `kind` may have changed on this replica.
    func generation(of kind: String) -> UInt64 {
        kindGenerations[kind] ?? 0
    }

    private func touch(_ kind: String) {
        kindGenerations[kind, default: 0] &+= 1
    }

    /// The cursor for a hello frame: nil (ask for full state) only when this
    /// replica has never seen or written anything.
    var helloCursor: UInt64? {
        (serverSeq == 0 && pending.isEmpty && generation == 0) ? nil : serverSeq
    }

    // MARK: Persistence ({rows, cursor, gcFloor, clock, pending} JSON blob)

    private struct Persisted: Codable {
        var v: Int
        /// Optional for snapshots written before cursor-integrity healing.
        var resyncEpoch: Int?
        var deviceId: String
        var serverSeq: UInt64
        var gcFloor: UInt64
        var clock: HlcClock
        var rows: [RegistryRow]
        var pending: [RegistryPendingBatch]
    }

    func toData() throws -> Data {
        let state = Persisted(
            v: 1, resyncEpoch: 1, deviceId: deviceId, serverSeq: serverSeq, gcFloor: gcFloor,
            clock: clock, rows: authoritative.values.flatMap(\.values),
            pending: pending)
        return try JSONEncoder().encode(state)
    }

    static func from(data: Data, deviceId: String) throws -> RegistryDoc {
        let state = try JSONDecoder().decode(Persisted.self, from: data)
        guard state.v == 1 else {
            throw DecodingError.dataCorrupted(
                .init(codingPath: [], debugDescription: "unknown registry snapshot version \(state.v)"))
        }
        let doc = RegistryDoc(deviceId: deviceId)
        doc.serverSeq = (state.resyncEpoch ?? 0) < 1 ? 0 : state.serverSeq
        doc.gcFloor = state.gcFloor
        doc.clock = state.clock
        doc.pending = state.pending
        for row in state.rows {
            doc.putAuthoritative(row)
        }
        return doc
    }

    // MARK: Server frames

    /// Apply a hello `state` frame. See `RegistryStateOutcome` for the shapes.
    @discardableResult
    func applyState(seq: UInt64, full: Bool, gcFloor: UInt64, rows: [RegistryRow]) -> RegistryStateOutcome {
        generation += 1
        if !full {
            for row in rows { putAuthoritative(row) }
            serverSeq = seq
            self.gcFloor = gcFloor
            return .delta
        }
        if seq < serverSeq {
            // The server lost state (reset/wipe). Local rows are the only
            // copy: keep them and re-seed the server with ORIGINAL clocks.
            let seed = authoritative.values.flatMap(\.values).map(rowToSeedOp)
            for row in rows { putAuthoritative(row) }
            serverSeq = seq
            self.gcFloor = gcFloor
            enqueueSeed(seed)
            return .reseeded
        }
        // Full replace — but local-only rows the server never saw (e.g. it
        // GC-jumped our cursor while we held unseeded rows) re-seed too.
        var incoming: [String: [String: RegistryRow]] = [:]
        for row in rows {
            incoming[row.kind, default: [:]][row.id] = row
        }
        var seed: [RegistryOp] = []
        for (kind, byId) in authoritative {
            for (id, row) in byId where incoming[kind]?[id] == nil {
                seed.append(rowToSeedOp(row))
            }
        }
        for kind in Set(authoritative.keys).union(incoming.keys) { touch(kind) }
        authoritative = incoming
        serverSeq = seq
        self.gcFloor = gcFloor
        guard !seed.isEmpty else { return .replaced }
        enqueueSeed(seed)
        return .reseeded
    }

    /// Apply a `rows` broadcast (merged truth for the touched rows).
    @discardableResult
    func applyRows(seq: UInt64, rows: [RegistryRow]) -> Bool {
        generation += 1
        for row in rows { putAuthoritative(row) }
        guard seq <= serverSeq + 1 else { return false }
        if seq > serverSeq { serverSeq = seq }
        return true
    }

    /// Retire an acked batch. The ack's seq is this device's row position and
    /// does not prove that interleaved remote rows were received.
    func ackBatch(_ batch: String, seq: UInt64) {
        let retired = pending.filter { $0.batch == batch }
        guard !retired.isEmpty else { return }
        pending.removeAll { $0.batch == batch }
        generation += 1
        for kind in Set(retired.flatMap { $0.ops.map(\.kind) }) { touch(kind) }
    }

    /// Batches to push: everything not already in flight on this connection.
    func takePushable() -> [RegistryPendingBatch] {
        var out: [RegistryPendingBatch] = []
        for ix in pending.indices where !pending[ix].inFlight {
            pending[ix].inFlight = true
            out.append(pending[ix])
        }
        return out
    }

    /// Connection dropped: everything unacked becomes pushable again.
    func markDisconnected() {
        for ix in pending.indices {
            pending[ix].inFlight = false
        }
    }

    private func putAuthoritative(_ row: RegistryRow) {
        authoritative[row.kind, default: [:]][row.id] = row
        touch(row.kind)
    }

    // MARK: Local writes

    private func nextHlc() -> Hlc {
        clock.next(nowMs: nowMs(), device: deviceId)
    }

    func enqueue(ops: [RegistryOp]) {
        guard !ops.isEmpty else { return }
        generation += 1
        for kind in Set(ops.map(\.kind)) { touch(kind) }
        // Batch ids only need device-lifetime uniqueness; the HLC of a fresh
        // tick provides exactly that.
        pending.append(RegistryPendingBatch(batch: "b-\(nextHlc())", ops: ops))
    }

    /// Seeds can exceed the server's 500-op batch cap on a large workspace —
    /// chunk them (the cascade-delete batches real writes produce never do).
    private func enqueueSeed(_ ops: [RegistryOp]) {
        guard !ops.isEmpty else { return }
        for start in stride(from: 0, to: ops.count, by: Self.seedChunkOps) {
            enqueue(ops: Array(ops[start..<min(start + Self.seedChunkOps, ops.count)]))
        }
    }

    func write(kind: String, id: String, op: RegistryOpType, set: [String: JSONValue]) {
        let sealed = sealedForWrite(kind: kind, id: id, set: set)
        enqueue(ops: [RegistryOp(kind: kind, id: id, op: op, set: sealed, hlc: nextHlc(), clocks: nil)])
    }

    /// Several row writes in ONE batch (a workspace's shortcut order).
    func write(_ writes: [(kind: String, id: String, op: RegistryOpType, set: [String: JSONValue])]) {
        let hlc = nextHlc()
        enqueue(
            ops: writes.map {
                RegistryOp(
                    kind: $0.kind, id: $0.id, op: $0.op, set: sealedForWrite(kind: $0.kind, id: $0.id, set: $0.set),
                    hlc: hlc, clocks: nil)
            })
    }

    /// Tombstone rows in ONE batch (a space delete cascades space + chats +
    /// sessions atomically).
    func deleteRows(_ keys: [(kind: String, id: String)]) {
        let hlc = nextHlc()
        enqueue(
            ops: keys.map {
                RegistryOp(kind: $0.kind, id: $0.id, op: .delete, set: nil, hlc: hlc, clocks: nil)
            })
    }

    // MARK: Overlay reads (authoritative + pending ops replayed)

    /// The row as this device should display it: authoritative + pending
    /// ops, its sealed fields opened (§6.1).
    func overlayRow(kind: String, id: String) -> RegistryRow? {
        rawOverlayRow(kind: kind, id: id).map(unsealed)
    }

    /// The row as stored: sealed fields as ciphertext, stand-ins as they are.
    func rawOverlayRow(kind: String, id: String) -> RegistryRow? {
        var row = authoritative[kind]?[id]
        for batch in pending {
            for op in batch.ops where op.kind == kind && op.id == id {
                if let next = applyOp(row, op).row {
                    row = next
                }
            }
        }
        guard let row, !row.deleted else { return nil }
        return row
    }

    /// All live rows of `kind`, overlay applied.
    func overlayRows(kind: String) -> [RegistryRow] {
        var ids = authoritative[kind].map { Array($0.keys) } ?? []
        var seen = Set(ids)
        for batch in pending {
            for op in batch.ops where op.kind == kind && !seen.contains(op.id) {
                seen.insert(op.id)
                ids.append(op.id)
            }
        }
        return ids.compactMap { overlayRow(kind: kind, id: $0) }
    }

    func rowExists(kind: String, id: String) -> Bool {
        rawOverlayRow(kind: kind, id: id) != nil
    }
}

// MARK: - Sealed fields (docs/design/e2e-chats.md §6, crates/doc registry/sealing.rs)

extension RegistryDoc {
    /// The row carrying a row's key: its own (`chats`, `bots`,
    /// `memoryStores`), the chat with the same id (`sessions`), or the
    /// workspace its `botId` names (every bot record).
    struct KeyRow {
        let kind: String
        let id: String
        let e2e: E2ERowE2e
    }

    func keyRow(kind: String, id: String, fields: [String: JSONValue]) -> KeyRow? {
        guard let rule = E2EFields.rule(kind) else { return nil }
        let target: (kind: String, id: String)
        switch rule.key {
        case .none: return nil
        case .own: return fields["e2e"]?.e2e.map { KeyRow(kind: kind, id: id, e2e: $0) }
        case .chat: target = ("chats", id)
        case .bot:
            guard let bot = fields["botId"]?.stringValue else { return nil }
            target = ("bots", bot)
        }
        return rawOverlayRow(kind: target.kind, id: target.id)?.fields["e2e"]?.e2e.map {
            KeyRow(kind: target.kind, id: target.id, e2e: $0)
        }
    }

    /// Unseal a row read from the replica. Rows of a kind with no sealed
    /// fields, and rows of plaintext chats and workspaces, pass through.
    func unsealed(_ row: RegistryRow) -> RegistryRow {
        opened(row).row
    }

    /// The row unsealed, and its sealed fields holding a newer plain write
    /// a key holder seals again (§6.2).
    func opened(_ row: RegistryRow) -> (row: RegistryRow, reseal: [String]) {
        guard let rule = E2EFields.rule(row.kind), !rule.sealed.isEmpty else { return (row, []) }
        let names = rule.sealed.map(\.field)
        let key = keyRow(kind: row.kind, id: row.id, fields: row.fields)
        let encrypted = key?.e2e.isOn ?? false
        guard encrypted || names.contains(where: { row.fields[E2EFields.sealedName($0)] != nil }) else {
            return (row, [])
        }
        let keys = key.flatMap { sealer?.keys(kind: $0.kind, id: $0.id, e2e: $0.e2e).read } ?? []
        var subset: [String: Any] = [:]
        for name in names {
            if let value = row.fields[name] { subset[name] = value.any }
            if let value = row.fields[E2EFields.sealedName(name)] { subset[E2EFields.sealedName(name)] = value.any }
        }
        let out = E2EFields.unsealFields(
            kind: row.kind, rowId: row.id, fields: subset, clocks: row.clocks.mapValues { $0 as Any }, keys: keys,
            encrypted: encrypted, cache: sealer)
        var next = row
        for name in names {
            next.fields.removeValue(forKey: E2EFields.sealedName(name))
            let value = out.fields[name].map(JSONValue.init(any:)) ?? .null
            if value.isNull { next.fields.removeValue(forKey: name) } else { next.fields[name] = value }
        }
        return (next, out.reseal)
    }

    /// `set`, a write of `kind/id`, with its sealed fields sealed when the
    /// key row is switched. Without a write key (no key ring yet, or none
    /// for this row): a cleared field is written, a value waits in `held`
    /// for the key, and a value that is its own stand-in is left out
    /// (`E2EFields.keylessWrite`, protocol/vectors/sealed-writes-v1.json, the
    /// desktop's rule). An encrypted row never gets plaintext in a sealed
    /// field from this device.
    func sealedForWrite(kind: String, id: String, set: [String: JSONValue]) -> [String: JSONValue] {
        guard let rule = E2EFields.rule(kind), set.keys.contains(where: { rule.standIn($0) != nil }) else {
            return set
        }
        let written = set.keys.filter { rule.standIn($0) != nil }
        var fields = rawOverlayRow(kind: kind, id: id)?.fields ?? [:]
        fields.merge(set) { $1 }
        guard let key = keyRow(kind: kind, id: id, fields: fields), key.e2e.isOn else {
            noteHeld(kind: kind, id: id, written: written, values: [:])
            return set
        }
        if let write = sealer?.keys(kind: key.kind, id: key.id, e2e: key.e2e).write,
            let sealed = try? E2EFields.sealFields(kind: kind, rowId: id, fields: set.mapValues(\.any), key: write)
        {
            noteHeld(kind: kind, id: id, written: written, values: [:])
            return sealed.mapValues(JSONValue.init(any:))
        }
        let out = E2EFields.keylessWrite(kind: kind, fields: set.mapValues(\.any))
        let values = out.held.mapValues(JSONValue.init(any:))
        noteHeld(kind: kind, id: id, written: written, values: values)
        if !values.isEmpty || !out.dropped.isEmpty {
            roomLog.warning(
                "e2e: no key for encrypted \(kind, privacy: .public) \(id, privacy: .public) yet; holding \(values.keys.sorted(), privacy: .public), leaving out \(out.dropped, privacy: .public)"
            )
        }
        return out.write.mapValues(JSONValue.init(any:))
    }

    /// A write of `written` (sealed fields) to `kind/id` replaces what was
    /// held for them; `values` is what of it waits for a key now.
    private func noteHeld(kind: String, id: String, written: [String], values: [String: JSONValue]) {
        let row = HeldRow(kind: kind, id: id)
        guard !values.isEmpty || held[row] != nil else { return }
        let raw = rawOverlayRow(kind: kind, id: id)
        var entry = held[row] ?? [:]
        for field in written { entry.removeValue(forKey: field) }
        for (field, value) in values {
            entry[field] = HeldValue(value: value, clock: raw.flatMap { Self.fieldClock($0, field) })
        }
        held[row] = entry.isEmpty ? nil : entry
    }

    /// A sealed field's clock on `row`: the newer of its plain and sealed
    /// halves.
    static func fieldClock(_ row: RegistryRow, _ field: String) -> Hlc? {
        [row.clocks[field], row.clocks[E2EFields.sealedName(field)]].compactMap { $0 }.max()
    }

    /// Write, sealed, the values held for want of a key whose rows have one
    /// now (the desktop's `RegistryDoc::write_held`). A held value another
    /// device's write of the field replaced since is dropped, as is a row
    /// that is gone; rows still without a key keep theirs. Returns how many
    /// rows it wrote.
    @discardableResult
    func writeHeld() -> Int {
        var writes: [(kind: String, id: String, op: RegistryOpType, set: [String: JSONValue])] = []
        for (row, values) in held {
            guard let raw = rawOverlayRow(kind: row.kind, id: row.id) else {
                held[row] = nil
                continue
            }
            let set = values.filter { Self.fieldClock(raw, $0.key) == $0.value.clock }.mapValues(\.value)
            guard !set.isEmpty else {
                held[row] = nil
                continue
            }
            guard !lacksWriteKey(kind: row.kind, id: row.id) else { continue }
            held[row] = nil
            writes.append((row.kind, row.id, .update, set))
        }
        if !writes.isEmpty { write(writes) }
        return writes.count
    }

    /// Whether a write of `kind/id` would lose its sealed fields: the row is
    /// encrypted and this device holds no key of it.
    func lacksWriteKey(kind: String, id: String) -> Bool {
        guard let row = rawOverlayRow(kind: kind, id: id), let key = keyRow(kind: kind, id: id, fields: row.fields),
            key.e2e.isOn
        else { return false }
        return sealer?.keys(kind: key.kind, id: key.id, e2e: key.e2e).write == nil
    }

    /// §6.2 for the owner field this phone writes on chat rows: a title a
    /// shipped client renamed in plaintext is sealed again by a key holder.
    /// Returns how many rows it wrote.
    @discardableResult
    func resealTitles() -> Int {
        var writes: [(kind: String, id: String, op: RegistryOpType, set: [String: JSONValue])] = []
        for row in overlayRowsRaw(kind: "chats") {
            guard row.fields["e2e"]?.e2e?.isOn == true else { continue }
            let (open, reseal) = opened(row)
            guard reseal.contains("title"), let title = open.fields["title"], !lacksWriteKey(kind: "chats", id: row.id)
            else { continue }
            writes.append(("chats", row.id, .update, ["title": title]))
        }
        if !writes.isEmpty { write(writes) }
        return writes.count
    }

    private func overlayRowsRaw(kind: String) -> [RegistryRow] {
        var ids = authoritative[kind].map { Array($0.keys) } ?? []
        var seen = Set(ids)
        for batch in pending {
            for op in batch.ops where op.kind == kind && !seen.contains(op.id) {
                seen.insert(op.id)
                ids.append(op.id)
            }
        }
        return ids.compactMap { rawOverlayRow(kind: kind, id: $0) }
    }
}
