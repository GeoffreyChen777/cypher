// On-device Loro doc persistence — the old mobile app's snapshot cache
// (kv.ts/loro-room.ts) and the engine's DocsStore, in file form: one snapshot
// per doc under Application Support. Docs load BEFORE the room join, so the
// UI renders instantly from local state (offline included) and the join's
// version vector turns the backfill incremental instead of a full snapshot.

import Foundation
import Loro

enum DocDisk {
    static var directory: URL {
        let base = FileManager.default.urls(
            for: .applicationSupportDirectory,
            in: .userDomainMask)[0]
            .appendingPathComponent("CypherDocs", isDirectory: true)
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base
    }

    /// The workspace registry's persisted blob ({rows, cursor, gcFloor,
    /// clock, pending} JSON — RegistryDoc.toData). Replaces the old `ws3_`
    /// Loro workspace snapshot; session docs stay Loro snapshots unchanged.
    static func registryURL(orgId: String, userId: String) -> URL {
        directory.appendingPathComponent("registry1_\(orgId)_\(userId).json")
    }

    // MARK: chat2 lineage snapshots (docs/design/chat2-sync.md C2)

    /// `c2_<id>.loro` = 8-byte magic + UInt64 LE room cursor + snapshot,
    /// written atomically in ONE file so doc content and cursor can never
    /// diverge (a restored/copied doc that disagreed with its own cursor was
    /// the root of the s2 redownload-forever class). Un-prefixed `<id>.loro`
    /// files from the retired s2 lineage are never read; LRU pruning ages
    /// them out.
    ///
    /// The magic names the room the cursor belongs to (docs/design/
    /// e2e-chats.md §5.3): `C2SNAP01` a `chat2` cursor, `C2SNAPE1` an `e2e1`
    /// one. A cursor read for another room than the one dialled counts as 0;
    /// the doc itself is kept (a converted chat keeps its history).
    private static let chat2Magic = Data("C2SNAP01".utf8)
    private static let e2e1Magic = Data("C2SNAPE1".utf8)

    private static func magic(room: String) -> Data {
        room == E2EEnvelope.room ? e2e1Magic : chat2Magic
    }

    static func chat2URL(for id: String) -> URL {
        let safe = id.replacingOccurrences(of: "/", with: "_")
        return directory.appendingPathComponent("c2_\(safe).loro")
    }

    /// `c2_<id>.honest` = the UInt64 LE cursor of the snapshot beside it,
    /// written when that cursor covers no row whose operations the doc
    /// parked (`ImportStatus.parks`). It vouches only for the cursor it
    /// names, so a snapshot written without it is never taken as honest.
    static func honestURL(for snapshot: URL) -> URL {
        snapshot.deletingPathExtension().appendingPathExtension("honest")
    }

    /// `c2_<id>.room` = the chat's RoomLedger as JSON: what the room holds.
    /// It describes the room, not the snapshot, so the two need no common
    /// write: a ledger behind its snapshot claims less (a duplicate push),
    /// and it never claims what the room lacks.
    static func ledgerURL(for snapshot: URL) -> URL {
        snapshot.deletingPathExtension().appendingPathExtension("room")
    }

    /// The saved room ledger; nil when absent or unreadable (the next hello
    /// rebuilds it from the room).
    static func loadLedger(id: String) -> RoomLedger? {
        guard let data = try? Data(contentsOf: ledgerURL(for: chat2URL(for: id))) else { return nil }
        return try? JSONDecoder().decode(RoomLedger.self, from: data)
    }

    /// Import the chat2 snapshot; returns its cursor, whether the `.honest`
    /// sidecar vouches for it and the room the cursor belongs to, or nil
    /// when absent or unreadable (caller starts fresh at cursor 0 — the room
    /// re-serves).
    static func loadChat2(into doc: LoroDoc, id: String) -> (cursor: UInt64, honest: Bool, room: String)? {
        let url = chat2URL(for: id)
        guard let data = try? Data(contentsOf: url), data.count >= 16 else { return nil }
        let room: String
        switch data.prefix(8) {
        case chat2Magic: room = "chat2"
        case e2e1Magic: room = E2EEnvelope.room
        default: return nil
        }
        let cursor = littleEndian(data.subdata(in: 8..<16))
        let vouched = (try? Data(contentsOf: honestURL(for: url))).map { $0.count == 8 && littleEndian($0) == cursor }
        guard data.count > 16 else { return (cursor, vouched ?? false, room) }
        guard
            let status = try? doc.importWith(
                bytes: data.subdata(in: 16..<data.count),
                origin: "disk")
        else { return nil }
        return (cursor, (vouched ?? false) && !status.parks, room)
    }

    private static func littleEndian(_ bytes: Data) -> UInt64 {
        var value: UInt64 = 0
        for (ix, byte) in bytes.enumerated() {
            value |= UInt64(byte) << (8 * ix)
        }
        return value
    }

    /// Chat snapshot writes, in the order they were asked for. Exporting a
    /// long session's doc takes tens of milliseconds (a 7.5MB doc: ~40ms on
    /// a Mac, more on a phone) — a hitch on the main thread just as a
    /// freshly synced transcript lands.
    private static let writer = DispatchQueue(label: "ai.mvp-lab.cypher.doc-disk", qos: .utility)

    /// `saveChat2` on the writer queue. Read `cursor` before the export runs:
    /// the doc can only gain rows meanwhile, and content ahead of its cursor
    /// costs a re-fetch, never a gap.
    static func saveChat2Later(
        doc: LoroDoc, id: String, cursor: UInt64, honest: Bool, room: String = "chat2", ledger: RoomLedger? = nil
    ) {
        writer.async {
            saveChat2(doc: doc, id: id, cursor: cursor, honest: honest, room: room)
            if let ledger { saveLedger(ledger, id: id) }
        }
    }

    static func saveLedger(_ ledger: RoomLedger, id: String) {
        guard let data = try? JSONEncoder().encode(ledger) else { return }
        try? data.write(to: ledgerURL(for: chat2URL(for: id)), options: .atomic)
    }

    /// Waits out every queued write (backgrounding: the app may be
    /// suspended next).
    static func finishWrites() {
        writer.sync {}
    }

    /// Atomically persist the chat2 doc snapshot + its room cursor, and
    /// whether that cursor is `honest`. The sidecar goes BEFORE a dishonest
    /// snapshot and comes AFTER an honest one, so a write cut short can only
    /// leave a snapshot unvouched for, never one vouched for wrongly.
    static func saveChat2(doc: LoroDoc, id: String, cursor: UInt64, honest: Bool = false, room: String = "chat2") {
        guard let snapshot = try? doc.export(mode: .snapshot) else { return }
        let url = chat2URL(for: id)
        let honestURL = honestURL(for: url)
        var le = cursor.littleEndian
        let cursorBytes = withUnsafeBytes(of: &le) { Data($0) }
        if !honest { try? FileManager.default.removeItem(at: honestURL) }
        var data = magic(room: room)
        data.append(cursorBytes)
        data.append(snapshot)
        guard (try? data.write(to: url, options: .atomic)) != nil else { return }
        if honest { try? cursorBytes.write(to: honestURL, options: .atomic) }
    }

    /// LRU-prune session snapshots (the workspace registry blob is always
    /// kept; a leftover `ws3_` Loro snapshot is retained for rollback).
    static func prune(keep: Int) {
        let fm = FileManager.default
        guard
            let files = try? fm.contentsOfDirectory(
                at: directory,
                includingPropertiesForKeys: [.contentModificationDateKey])
        else { return }
        // A snapshot's `.honest` and `.room` sidecars go with it, and count
        // for nothing.
        let sessions = files.filter {
            !$0.lastPathComponent.hasPrefix("ws3_") && !$0.lastPathComponent.hasPrefix("registry1_")
                && $0.pathExtension != "honest" && $0.pathExtension != "room"
        }
        guard sessions.count > keep else { return }
        let sorted = sessions.sorted {
            let a =
                (try? $0.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
            let b =
                (try? $1.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
            return a > b
        }
        for stale in sorted.dropFirst(keep) {
            try? fm.removeItem(at: honestURL(for: stale))
            try? fm.removeItem(at: ledgerURL(for: stale))
            try? fm.removeItem(at: stale)
        }
    }

    /// Sign-out hygiene: local doc state belongs to the signed-in identity.
    static func wipeAll() {
        // After the writes already queued, or one would bring a doc back.
        writer.sync {
            try? FileManager.default.removeItem(at: directory)
        }
    }
}

extension ImportStatus {
    /// Some imported operations wait on ones this doc lacks. Loro parks
    /// them, and a snapshot export leaves them out, so a cursor advanced
    /// over them claims rows the saved doc doesn't hold.
    var parks: Bool { !(pending?.isEmpty ?? true) }
}

/// Debounced snapshot persistence shared by the doc stores: poke on every
/// change; `save` runs ~1.5s after the last poke, and `flush` forces it
/// (backgrounding, store teardown). The closure captures whatever must be
/// written together (e.g. a chat2 doc AND its cursor — one atomic file).
@MainActor
final class DocSaver {
    private let save: () -> Void
    private var generation = 0
    private var dirty = false

    init(save: @escaping () -> Void) {
        self.save = save
    }

    func poke() {
        dirty = true
        generation += 1
        let expected = generation
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard let self, self.generation == expected else { return }
            self.flush()
        }
    }

    func flush() {
        guard dirty else { return }
        dirty = false
        save()
    }
}

/// DocSaver's registry twin: debounced persistence for the registry blob.
/// Poke on every mutation; the blob writes ~1.5s after the last poke, and
/// `flush` forces it (backgrounding, store teardown).
@MainActor
final class RegistrySaver {
    private let url: URL
    private let data: () -> Data?
    private var generation = 0
    private var dirty = false

    init(url: URL, data: @escaping () -> Data?) {
        self.url = url
        self.data = data
    }

    func poke() {
        dirty = true
        generation += 1
        let expected = generation
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard let self, self.generation == expected else { return }
            self.flush()
        }
    }

    func flush() {
        guard dirty else { return }
        dirty = false
        guard let data = data() else { return }
        try? data.write(to: url, options: .atomic)
    }
}
