// An earlier topic's doc, pulled once (docs/design/workspace-segments.md
// §8.1): a closed topic is sealed — its room's final checkpoint is exactly
// its content — so this phone fetches it over HTTPS (`GET /checkpoint`,
// then `GET /rows` after it) when its card is opened, keeps no socket, is
// never one of the live chats, and caches the doc on disk under a 64 MB LRU
// cap. A closed doc can't change, so a complete cached copy never goes
// stale and its next open costs no network at all.
//
// An encrypted topic is pulled from `e2e1/{chatId}` through its E2ERoomCipher;
// a cached cursor counts only for the room it was read in (docs/design/
// e2e-chats.md §5.3).

import Foundation
import Loro

/// The on-disk cache of closed topics' docs, least recently opened first
/// out once it holds more than `capBytes`.
enum TopicDocCache {
    static let capBytes: Int64 = 64 * 1024 * 1024

    /// One cached doc: its size, when it was last opened, and whether a pull
    /// completed into it (then it needs no network again).
    struct Entry: Codable, Hashable, Sendable {
        var id: String
        var bytes: Int64
        var usedAt: Int64
        var complete: Bool
        /// The room the cursor was read in; `chat2` when absent.
        var room: String? = nil
    }

    static var directory: URL {
        let base = DocDisk.directory.appendingPathComponent("topics", isDirectory: true)
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base
    }

    static func url(for chatId: String) -> URL {
        directory.appendingPathComponent("t_\(chatId.replacingOccurrences(of: "/", with: "_")).loro")
    }

    private static var indexURL: URL { directory.appendingPathComponent("index.json") }

    static func loadIndex() -> [Entry] {
        guard let data = try? Data(contentsOf: indexURL) else { return [] }
        return (try? JSONDecoder().decode([Entry].self, from: data)) ?? []
    }

    private static func saveIndex(_ entries: [Entry]) {
        guard let data = try? JSONEncoder().encode(entries) else { return }
        try? data.write(to: indexURL, options: .atomic)
    }

    /// Which entries go so the rest fit in `cap`: least recently used first,
    /// never `keep` (the doc being opened).
    static func evictions(_ entries: [Entry], cap: Int64, keep: String?) -> [String] {
        var total = entries.reduce(Int64(0)) { $0 + $1.bytes }
        var out: [String] = []
        for entry in entries.sorted(by: { ($0.usedAt, $0.id) < ($1.usedAt, $1.id) }) where total > cap {
            guard entry.id != keep else { continue }
            total -= entry.bytes
            out.append(entry.id)
        }
        return out
    }

    /// The cached snapshot of `chatId` (8-byte LE room cursor + snapshot),
    /// imported into `doc`; its cursor, or nil when none is cached.
    static func read(_ chatId: String, into doc: LoroDoc) -> UInt64? {
        guard let data = try? Data(contentsOf: url(for: chatId)), data.count >= 8 else { return nil }
        var cursor: UInt64 = 0
        for (ix, byte) in data.prefix(8).enumerated() { cursor |= UInt64(byte) << (8 * ix) }
        if data.count > 8, (try? doc.importWith(bytes: data.subdata(in: 8..<data.count), origin: "disk")) == nil {
            return nil
        }
        return cursor
    }

    /// Write `doc` for `chatId`, note its use, and evict past the cap.
    static func write(
        _ chatId: String, doc: LoroDoc, cursor: UInt64, complete: Bool, now: Int64, room: String = "chat2"
    ) {
        guard let snapshot = try? doc.export(mode: .snapshot) else { return }
        var le = cursor.littleEndian
        var data = withUnsafeBytes(of: &le) { Data($0) }
        data.append(snapshot)
        guard (try? data.write(to: url(for: chatId), options: .atomic)) != nil else { return }
        var index = loadIndex().filter { $0.id != chatId }
        index.append(
            Entry(
                id: chatId, bytes: Int64(data.count), usedAt: now, complete: complete,
                room: room == "chat2" ? nil : room))
        let gone = evictions(index, cap: capBytes, keep: chatId)
        for id in gone { try? FileManager.default.removeItem(at: url(for: id)) }
        saveIndex(index.filter { !gone.contains($0.id) })
    }

    /// Note that `chatId`'s cached doc was opened again.
    static func touch(_ chatId: String, now: Int64) {
        var index = loadIndex()
        guard let ix = index.firstIndex(where: { $0.id == chatId }) else { return }
        index[ix].usedAt = now
        saveIndex(index)
    }

    static func wipeAll() {
        try? FileManager.default.removeItem(at: directory)
    }
}

/// Pulls one closed topic's doc and reads its entries.
@MainActor
final class TopicDocLoader {
    enum Failure: Error, Equatable {
        /// Nothing cached and the room couldn't be reached.
        case unreachable
        /// An encrypted topic this phone holds no key of yet.
        case locked
    }

    private let doc = LoroDoc()
    private var cursor: UInt64 = 0
    /// The room answered the pull (its state frame arrived).
    private var answered = false

    /// `chatId`'s entries: from a complete cached copy at once, else after
    /// one HTTPS pull (a partial cached copy, or this phone's own copy of a
    /// chat it had open before it closed, makes the pull incremental).
    /// `choice`: the room the topic's row names (E2ERoomChoice); an
    /// encrypted one is pulled from `e2e1` with its keys.
    static func entries(chatId: String, config: AppConfig, choice: E2ERoomChoice = .chat2) async -> Result<
        [MessageEntry], Failure
    > {
        let loader = TopicDocLoader()
        return await loader.load(chatId: chatId, config: config, choice: choice)
    }

    private func load(chatId: String, config: AppConfig, choice: E2ERoomChoice) async -> Result<
        [MessageEntry], Failure
    > {
        let doc = self.doc
        let now = nowMs()
        let room = choice.room ?? E2EEnvelope.room
        let cached = TopicDocCache.loadIndex().first { $0.id == chatId }
        let (cachedCursor, live) = await Task.detached(priority: .userInitiated) {
            let topic = TopicDocCache.read(chatId, into: doc)
            let live = topic == nil ? DocDisk.loadChat2(into: doc, id: chatId) : nil
            return (topic, live)
        }.value
        let cachedRoom = cached?.room ?? "chat2"
        // A cursor read in another room counts as 0; the doc is kept.
        let topicCursor = cachedRoom == room ? cachedCursor : nil
        cursor = topicCursor ?? (live?.room == room ? live?.cursor : nil) ?? 0
        if cached?.complete == true, cachedRoom == room, cachedCursor != nil {
            TopicDocCache.touch(chatId, now: now)
            return .success(SessionStore.decodeEntries(from: doc) ?? [])
        }
        let cipher: E2ERoomCipher?
        switch choice {
        case .locked:
            // What this phone already held of it still reads.
            let entries = SessionStore.decodeEntries(from: doc) ?? []
            return entries.isEmpty ? .failure(.locked) : .success(entries)
        case .chat2: cipher = nil
        case .e2e1(let keys): cipher = E2ERoomCipher(chatId: chatId, keys: keys)
        }
        let client = ChatRoomClient(
            chatId: chatId, device: config.deviceId,
            urlProvider: { nil },
            checkpointRequest: { [config] in await config.chat2CheckpointRequest(chatId: chatId, room: room) },
            rowsRequest: { [config] after in await config.chat2RowsRequest(chatId: chatId, after: after, room: room) },
            pushRequest: { _ in nil },
            delegate: delegate(), cipher: cipher)
        await client.pullSync()
        await client.stop()
        let entries = SessionStore.decodeEntries(from: doc) ?? []
        guard answered || cursor > 0 else { return .failure(.unreachable) }
        let complete = answered
        let cursor = self.cursor
        await Task.detached(priority: .utility) {
            TopicDocCache.write(chatId, doc: doc, cursor: cursor, complete: complete, now: now, room: room)
        }.value
        return .success(entries)
    }

    private func delegate() -> ChatRoomClient.Delegate {
        ChatRoomClient.Delegate(
            cursor: { [weak self] in self?.cursor ?? 0 },
            containsFrontier: { [weak self] frontier in
                guard !frontier.isEmpty, let self, let vv = try? VersionVector.decode(bytes: frontier),
                    !vv.toHashmap().isEmpty
                else { return false }
                return self.doc.oplogVv().includesVv(other: vv)
            },
            applyCheckpoint: { [weak self] bytes, seq in
                guard let doc = self?.doc else { return false }
                let ok = await Task.detached(priority: .userInitiated) {
                    (try? doc.importWith(bytes: bytes, origin: "remote")) != nil
                }.value
                guard ok, let self else { return false }
                self.cursor = max(self.cursor, seq)
                return true
            },
            applyRow: { [weak self] bytes, seq in
                guard let self else { return }
                _ = try? self.doc.importWith(bytes: bytes, origin: "remote")
                self.cursor = max(self.cursor, seq)
            },
            advanceCursor: { [weak self] seq in
                guard let self else { return }
                self.cursor = max(self.cursor, seq)
            },
            clampCursor: { [weak self] seq in self?.cursor = seq },
            setCursor: { [weak self] seq in self?.cursor = seq },
            event: { _ in },
            ledgerRebase: { [weak self] _, _ in
                self?.answered = true
                return .max
            },
            skipRow: { [weak self] seq in
                guard let self else { return }
                self.cursor = max(self.cursor, seq)
            })
    }
}
