// Where an encrypted chat lives and the sealing hook of its room — the iOS
// twin of crates/sync/src/chat_client/cipher.rs and the engine's room choice
// (docs/design/e2e-chats.md §4.4, §5.3).
//
// Everything above the hook is unchanged: the push queue keeps plaintext
// Loro updates (sealed only when the frame is built, so a batch can move
// between rooms), the doc imports plaintext, and CRDT merges happen exactly
// as in a plaintext chat. A row that doesn't open is skipped and the cursor
// advances (as a malformed row always was); a checkpoint whose
// `checkpointId` or frontier doesn't match the advertised frontier is a torn
// pair, and the client dials again.

import Foundation

/// What a chat's encryption means for its transcript.
enum E2EChatState: Equatable {
    case plain
    /// Synced through `e2e1`, sealed.
    case encrypted
    /// Encrypted, and this device holds no key of it yet.
    case locked
}

/// Which room a chat syncs through (§5.3).
enum E2ERoomChoice: Equatable {
    /// `chat2/{id}`: no `e2e`, or a conversion still seeding.
    case chat2
    /// `e2e1/{id}` with the keys this device holds.
    case e2e1(E2ERowKeys)
    /// Encrypted, and this device holds no key of it yet: nothing dials
    /// until one arrives (a notice says why).
    case locked

    var room: String? {
        switch self {
        case .chat2: return "chat2"
        case .e2e1: return E2EEnvelope.room
        case .locked: return nil
        }
    }

    /// The chat row's `e2e` decides; `stubbed`: its chat2 room said it is an
    /// encrypted chat's stub (a cold start that dialled before the registry
    /// arrived), so it is encrypted whatever the row says yet.
    static func of(e2e: E2ERowE2e?, stubbed: Bool, keys: (E2ERowE2e) -> E2ERowKeys) -> E2ERoomChoice {
        guard let e2e, e2e.isOn else { return stubbed ? .locked : .chat2 }
        let held = keys(e2e)
        return held.read.isEmpty ? .locked : .e2e1(held)
    }
}

/// One encrypted chat's sealing hook, shared by its room client (an actor)
/// and its store (the main actor), so it keeps its keys behind a lock.
final class E2ERoomCipher: @unchecked Sendable {
    let chatId: String
    private let lock = NSLock()
    private var held: E2ERowKeys
    private var unreadable = 0
    /// Re-read the chat row and the ring (a key id the cache doesn't know
    /// arrived); nil when nothing changed.
    private let refresh: @Sendable () async -> E2ERowKeys?

    init(chatId: String, keys: E2ERowKeys, refresh: @escaping @Sendable () async -> E2ERowKeys? = { nil }) {
        self.chatId = chatId
        held = keys
        self.refresh = refresh
    }

    var keys: E2ERowKeys { lock.withLock { held } }

    func update(_ keys: E2ERowKeys) {
        lock.withLock { held = keys }
    }

    var canWrite: Bool { keys.write != nil }

    /// Rows that didn't open this session ("Some messages couldn't be
    /// verified and aren't shown").
    var unreadableRows: Int { lock.withLock { unreadable } }

    private func binding(row batchId: String, device: String) -> E2EBinding {
        .row(chatId: chatId, room: E2EEnvelope.room, batchId: batchId, device: device)
    }

    /// Fixed AAD `batchId` binding for `e2e1` `FRAME.stream` (0x0c) payloads
    /// (W3-4), matching Rust `EPHEMERAL_STREAM_BATCH_ID = "stream"`.
    static let ephemeralStreamBatchId = "stream"

    /// Seal a pushed row; nil while this device holds no write key (the
    /// batch stays queued). `device` is this device's id as the room records
    /// it (the hello's `device`, the HTTP push's `?device=`).
    func sealRow(batchId: String, device: String, update: Data) -> Data? {
        guard let key = keys.write else { return nil }
        return try? E2EEnvelope.seal(update, key: key, binding: binding(row: batchId, device: device))
    }

    /// Seal an ephemeral streaming delta (`FRAME.stream`, 0x0c) as a `"row"`
    /// envelope bound to `ephemeralStreamBatchId` and `device`.
    func sealStream(device: String, update: Data) -> Data? {
        sealRow(batchId: Self.ephemeralStreamBatchId, device: device, update: update)
    }

    /// Open with the keys held, refreshing them once on an unknown key id.
    private func open(_ sealed: Data, binding: E2EBinding) async throws -> Data {
        do {
            return try E2EEnvelope.open(sealed, keys: keys.read, binding: binding)
        } catch let refusal as E2ERefusal where refusal == .unknownKey {
            guard let fresh = await refresh() else { throw E2ERefusal.unknownKey }
            update(fresh)
            return try E2EEnvelope.open(sealed, keys: fresh.read, binding: binding)
        }
    }

    /// A row read from the room, opened with the `row` frame's `batchId`
    /// and `device` as the binding; nil (logged, counted) when it doesn't
    /// open: the row is skipped and the cursor still advances.
    func openRow(batchId: String?, device: String?, payload: Data) async -> Data? {
        do {
            guard let batchId, let device else { throw E2ERefusal.malformed }
            return try await open(payload, binding: binding(row: batchId, device: device))
        } catch {
            lock.withLock { unreadable += 1 }
            let reason = (error as? E2ERefusal)?.reason ?? "malformed"
            roomLog.warning(
                "e2e: row failed authentication; skipping row (chat \(self.chatId, privacy: .public), batch \(batchId ?? "?", privacy: .public), device \(device ?? "?", privacy: .public): \(reason, privacy: .public))"
            )
            return nil
        }
    }

    /// An ephemeral streaming delta (`FRAME.stream`, 0x0c), opened with fixed
    /// `batchId = "stream"` and the frame's `device`. Unlike `openRow`, refusal
    /// drops the ephemeral delta WITHOUT incrementing `unreadableRows`.
    func openStream(device: String?, payload: Data) async -> Data? {
        do {
            guard let device, !device.isEmpty else { throw E2ERefusal.malformed }
            return try await open(
                payload, binding: binding(row: Self.ephemeralStreamBatchId, device: device))
        } catch {
            let reason = (error as? E2ERefusal)?.reason ?? "malformed"
            roomLog.warning(
                "e2e: ephemeral stream frame failed authentication; dropping (chat \(self.chatId, privacy: .public), device \(device ?? "?", privacy: .public): \(reason, privacy: .public))"
            )
            return nil
        }
    }

    /// The frontier a `state` frame advertises for the checkpoint covering
    /// `seq`; nil when it doesn't open (the checkpoint is then fetched, and
    /// its pair can't be confirmed: torn).
    func openFrontier(seq: UInt64, sealed: Data) async -> (id: Data, frontier: Data)? {
        guard !sealed.isEmpty else { return nil }
        do {
            let plain = try await open(
                sealed, binding: .frontier(chatId: chatId, room: E2EEnvelope.room, seqCovered: seq))
            return try E2EEnvelope.parseFrontier(plain)
        } catch {
            let reason = (error as? E2ERefusal)?.reason ?? "malformed"
            roomLog.warning(
                "e2e: the room's frontier didn't open (chat \(self.chatId, privacy: .public): \(reason, privacy: .public))"
            )
            return nil
        }
    }

    /// A downloaded checkpoint, opened and checked against the advertised
    /// frontier (`nil`: that frontier didn't open, so the pair is torn).
    /// Returns the Loro snapshot.
    func openCheckpoint(seq: UInt64, sealed: Data, advertised: (id: Data, frontier: Data)?) async throws -> Data {
        let plain = try await open(
            sealed, binding: .checkpoint(chatId: chatId, room: E2EEnvelope.room, seqCovered: seq))
        let body = try E2EEnvelope.parseCheckpoint(plain)
        guard let advertised, advertised.id == body.id, advertised.frontier == body.frontier else {
            throw E2ERefusal.tornCheckpoint
        }
        return body.snapshot
    }
}
