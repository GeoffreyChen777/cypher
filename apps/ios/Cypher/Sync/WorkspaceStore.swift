// Workspace registry mirror — the iOS analogue of the desktop's RegistryDoc
// host (crates/doc/src/registry.rs + crates/engine WorkspaceHost). Joins the
// per-user `/registry/{orgId}/ws` room, projects the row table into typed
// rows, and performs the writes the writer discipline allows a viewer device:
// chat creates, archives, renames, seen marks, and device/space deletes. iOS is a viewport, not an
// engine device, so it owns no device row; it does publish a presence beat
// (registry presence replaced the old ws room's ephemeral store).
//
// Reads are OVERLAY reads: the server's authoritative rows plus the pending
// op-batch queue replayed on top (optimistic local writes, retired on ack).
// Encrypted rows are unsealed before they are decoded and sealed as they are
// written (RegistryDoc.sealer, docs/design/e2e-chats.md §6.1), so every view
// sees the same typed values as for a plaintext row.
// Field names are identical to the old Loro rows (camelCase, epoch-ms
// timestamps) so the projection — and every view above it — is unchanged.

import Foundation
import Observation

@MainActor
@Observable
final class WorkspaceStore: WorkspaceData {
    private(set) var devices: [DeviceRow] = []
    private(set) var spaces: [Space] = []
    private(set) var chats: [Chat] = []
    private(set) var sessions: [String: SessionRow] = [:]
    private(set) var presence: [String: Int64] = [:]  // deviceId → last beat ms
    private(set) var presenceMode = RegistryPresenceMode()
    /// Observed set of currently online device IDs. Updated only on actual
    /// offline↔online transitions (never on steady-state heartbeat renewals),
    /// so SwiftUI views reading `deviceOnline(_:)` refresh immediately when a
    /// peer comes online, leaves, or expires without churning on every beat.
    private(set) var onlineDevices: Set<String> = []
    private(set) var connected = false
    /// Workspaces (registry `bots` rows), oldest first.
    private(set) var bots: [Bot] = []
    /// Every workspace record (WorkspaceStore+Bots.swift writes them).
    private(set) var botRecords = BotRecords()
    /// Monotonic version bumped ONLY when `botRecords.segments` or
    /// `botRecords.work` change, isolating History views from unrelated
    /// registry/record churn.
    private(set) var historyVersion: UInt64 = 1

    /// Presence entries older than this are expired in legacy mode (mirrors
    /// the desktop host's 45s freshness window = 3 missed 15s beats, measured
    /// from RECEIPT — beats carry the sender's wall clock, which we never
    /// trust for freshness).
    static let presenceTtlMs: Int64 = presenceFreshMs
    /// Safety TTL for peer presence when `conn_presence` is active without
    /// legacy peers (W3-5: 120s safety beats, immediate offline on
    /// `presence_gone`, 180s fallback ceiling).
    static let connPresenceTtlMs: Int64 = 180_000
    /// Active peer freshness TTL (`180s` when `conn_presence` is relaxed, `45s` otherwise).
    var activePresenceTtlMs: Int64 {
        presenceMode.isRelaxed ? Self.connPresenceTtlMs : Self.presenceTtlMs
    }
    /// Grace window during a post-suspension registry redial: devices that were
    /// online right before suspension remain tentatively online until either
    /// the fresh `.state` frame arrives, `.disconnected` fires, or this window
    /// elapses, avoiding transient "Device offline" flashes on fast reconnects.
    static let postSuspensionPresenceGraceMs: Int64 = 2_000

    /// Chats being deleted: hidden at once while the host is told first
    /// (see `deleteChat`), so the list never waits on the network.
    @ObservationIgnored private var deleting: Set<String> = []
    /// Snapshot of `deleting` used by the last `chats` projection.
    @ObservationIgnored private var projectedDeleting: Set<String> = []
    /// Cached `ChatTree` rebuilt only when `chats` actually changes.
    @ObservationIgnored private var cachedChatTree: ChatTree?
    /// Monotonic version bumped whenever `botRecords.segments` or
    /// `botRecords.decisions` changes (or `doc`/`keys` reset).
    @ObservationIgnored private var topicLeadVersionCounter: UInt64 = 1
    /// Non-observed mirror of `(historyVersion, segments, work)` read through
    /// `historySnapshot()` so History views subscribe ONLY to `historyVersion`.
    @ObservationIgnored private var latestHistorySnapshot = HistoryRecordsSnapshot()
    /// The replica. Internal so WorkspaceStore+Bots.swift can write record
    /// rows; every write is followed by `afterLocalWrite()`.
    @ObservationIgnored private(set) var doc: RegistryDoc {
        didSet {
            projectedGenerations = [:]
            projectedDeleting = []
            cachedChatTree = nil
            topicLeadVersionCounter &+= 1
            historyVersion &+= 1
            latestHistorySnapshot = HistoryRecordsSnapshot(
                version: historyVersion,
                segments: botRecords.segments,
                work: botRecords.work)
            if doc.sealer == nil { doc.sealer = config.e2e?.cache }
        }
    }
    /// Told after every projection: session stores look again at which room
    /// their chat names (an encryption switch, a key that arrived).
    @ObservationIgnored var onProject: (() -> Void)?
    /// The kind generations the workspace records were last projected at
    /// (`projectWorkspaces`), so a frame that touched no record kind costs
    /// nothing.
    @ObservationIgnored private var projectedGenerations: [String: UInt64] = [:]
    @ObservationIgnored private var client: RegistryClient?
    @ObservationIgnored private var saver: RegistrySaver?
    @ObservationIgnored private var presenceReceivedAt: [String: Int64] = [:]
    @ObservationIgnored private var preSuspensionOnlineDevices: Set<String> = []
    @ObservationIgnored private var postSuspensionPresenceGraceUntil: Int64?
    @ObservationIgnored private var presenceExpiryTask: Task<Void, Never>?
    @ObservationIgnored var clockMs: () -> Int64 = nowMs
    private let config: AppConfig
    private let transport: any WebSocketTransport
    private let clock: any RoomClock

    /// `pendingActivity` lets the registry room's presence beat carry the
    /// viewport's periodic activity refresh. That beat already flows every 15s
    /// and bills 20:1, so the refresh rides free; sent over HTTP it cost a full
    /// billable request every time.
    init(
        config: AppConfig, initialDocument: RegistryDoc? = nil,
        pendingActivity: @escaping @MainActor @Sendable () -> ActivityReport? = { nil },
        transport: any WebSocketTransport = URLSessionWebSocketTransport(
            maximumMessageSize: URLSessionWebSocketTransport.roomMaximumMessageSize),
        clock: any RoomClock = SystemRoomClock()
    ) {
        self.config = config
        self.doc = initialDocument ?? RegistryDoc(deviceId: config.deviceId)
        self.pendingActivity = pendingActivity
        self.transport = transport
        self.clock = clock
        if doc.sealer == nil { doc.sealer = config.e2e?.cache }
        project()
    }

    /// The key ring gained a version: sealed fields that didn't open may
    /// now, so every kind decodes again.
    func keysChanged() {
        projectedGenerations = [:]
        cachedChatTree = nil
        topicLeadVersionCounter &+= 1
        historyVersion &+= 1
        latestHistorySnapshot = HistoryRecordsSnapshot(
            version: historyVersion,
            segments: botRecords.segments,
            work: botRecords.work)
        project(forceOnProject: true)
        resealIfDue()
    }

    var chatTree: ChatTree {
        let currentChats = chats
        if let cachedChatTree { return cachedChatTree }
        let built = ChatTree(currentChats)
        cachedChatTree = built
        return built
    }

    var topicLeadVersion: UInt64? { topicLeadVersionCounter }

    func historySnapshot() -> HistoryRecordsSnapshot {
        let _ = historyVersion
        return latestHistorySnapshot
    }

    /// §6.2: a title a shipped client renamed in plaintext is sealed again.
    /// And what this phone wrote to an encrypted row before it had the key
    /// (`RegistryDoc.held`) is written, sealed, now that it may have it.
    private func resealIfDue() {
        let resealed = doc.resealTitles()
        let held = doc.writeHeld()
        guard resealed + held > 0 else { return }
        if resealed > 0 { roomLog.info("e2e: sealing a plaintext rename again") }
        if held > 0 { roomLog.info("e2e: values held for a key written, sealed") }
        afterLocalWrite()
    }

    private let pendingActivity: @MainActor @Sendable () -> ActivityReport?

    func start() {
        guard client == nil else { return }
        // Local-first: hydrate from the on-device blob before joining — the
        // sidebar renders immediately and the hello backfills from our
        // cursor. First run after the update: no blob → cursor null → the
        // server's full state (the engines already seeded everything).
        let blobURL = DocDisk.registryURL(orgId: config.orgId, userId: config.userId)
        if let data = try? Data(contentsOf: blobURL),
            let loaded = try? RegistryDoc.from(data: data, deviceId: config.deviceId)
        {
            doc = loaded
        }
        project()
        saver = RegistrySaver(url: blobURL) { [weak self] in
            try? self?.doc.toData()
        }

        let delegate = RegistryClient.Delegate(
            helloCursor: { [weak self] in self?.doc.helloCursor ?? nil },
            takePushable: { [weak self] in self?.doc.takePushable() ?? [] },
            resetPushable: { [weak self] in
                self?.doc.markDisconnected()
            },
            acknowledge: { [weak self] batch, seq in
                guard let self else { return }
                self.doc.ackBatch(batch, seq: seq)
                self.project()
                self.saver?.poke()
            },
            event: { [weak self] event in self?.handle(event) },
            pendingActivity: { [pendingActivity] in pendingActivity() }
        )
        let client = RegistryClient(
            device: config.deviceId,
            urlProvider: { [config] in await config.registrySocketURL() },
            rowsPageRequest: { [config] query in
                await config.registryRowsRequest(query)
            },
            pushRequest: { [config] in
                await config.registryPushRequest()
            },
            delegate: delegate, transport: transport, clock: clock)
        self.client = client
        Task { await client.start() }
    }

    /// Backgrounding hook: persist immediately.
    func flushToDisk() {
        saver?.flush()
    }

    /// Backgrounding / expiration hook: snapshot currently online devices so a
    /// fast post-suspension redial does not briefly flash "Device offline"
    /// before the fresh `.state` presence beats arrive.
    func snapshotOnlineDevicesForSuspension() {
        guard connected else {
            preSuspensionOnlineDevices.removeAll()
            return
        }
        let now = clockMs()
        let ttl = activePresenceTtlMs
        preSuspensionOnlineDevices = Set(
            presenceReceivedAt.compactMap { deviceId, received in
                now - received < ttl ? deviceId : nil
            })
    }

    /// Foreground hook: revive the room (see `RegistryClient.kick`).
    func kickRoom(afterSuspension: Bool = false) {
        if afterSuspension {
            if connected, !preSuspensionOnlineDevices.isEmpty {
                postSuspensionPresenceGraceUntil = clockMs() + Self.postSuspensionPresenceGraceMs
            } else {
                clearPostSuspensionPresenceGrace()
            }
            syncOnlineDevices()
            for relay in relayClients.values {
                Task { await relay.resetAfterSuspension() }
            }
        }
        guard let client else { return }
        Task { await client.kick(afterSuspension: afterSuspension) }
    }

    /// Send a notification report (`event` / `activity`) over the joined
    /// registry socket when negotiated (N2, docs/design/do-cost.md).
    func notify(path: String, body: Data) async throws -> (Int, Data) {
        guard let client else { throw RegistryNotifyError.unavailable }
        return try await client.notify(path: path, body: body)
    }

    func stop() {
        saver?.flush()
        presenceExpiryTask?.cancel()
        presenceExpiryTask = nil
        if let client {
            Task { await client.stop() }
        }
        client = nil
        for relay in relayClients.values {
            Task { await relay.close() }
        }
        relayClients.removeAll()
        connected = false
        presenceMode = RegistryPresenceMode()
        presence.removeAll()
        presenceReceivedAt.removeAll()
        clearPostSuspensionPresenceGrace()
        if !onlineDevices.isEmpty {
            onlineDevices = []
        }
        config.trust?.registryLeft()
        config.e2e?.registryLeft()
    }

    private func clearPostSuspensionPresenceGrace() {
        postSuspensionPresenceGraceUntil = nil
        preSuspensionOnlineDevices.removeAll()
    }

    // MARK: Server events (delivered in frame order — rows before ack)

    func handle(_ event: RegistryEvent) {
        switch event {
        case .state(let seq, let full, let gcFloor, let rows, let beats):
            // On a state frame with full=true and seq < our cursor (server
            // wiped), applyState keeps local rows and re-seeds them as
            // upserts carrying their ORIGINAL per-field clocks; the client
            // pushes those pending batches right after this returns.
            let outcome = doc.applyState(seq: seq, full: full, gcFloor: gcFloor, rows: rows)
            if outcome == .reseeded {
                roomLog.info("registry: server behind local state; re-seeding")
            }
            clearPostSuspensionPresenceGrace()
            let now = clockMs()
            if presenceMode.connPresence {
                presence.removeAll()
                presenceReceivedAt.removeAll()
            }
            for (device, at) in beats {
                presence[device] = at
                presenceReceivedAt[device] = now
            }
            syncOnlineDevices(now: now)
            project()
            saver?.poke()
            resealIfDue()
        case .connected:
            connected = true
            config.trust?.registryJoined()
            config.e2e?.registryJoined()
        case .trust(let length, let e2e):
            config.trust?.registryHead(length)
            if let e2e { config.e2e?.registryHead(e2e) }
        case .clients(let clients):
            config.e2e?.clients = clients
        case .rows(let seq, let rows):
            let contiguous = doc.applyRows(seq: seq, rows: rows)
            project()
            saver?.poke()
            resealIfDue()
            if !contiguous {
                roomLog.warning("registry: broadcast seq gap (seq=\(seq)); redialing")
                if let client {
                    Task { await client.redial() }
                }
            }
        case .ack(let batch, let seq, _):
            // Rows for this batch already arrived (server orders rows before
            // ack), so retiring the optimistic overlay can't flicker — and if
            // our op lost LWW, the merged row is now the truth on display.
            doc.ackBatch(batch, seq: seq)
            project()
            saver?.poke()
        case .presence(let device, let at):
            let now = clockMs()
            presence[device] = at
            presenceReceivedAt[device] = now
            syncOnlineDevices(now: now)
        case .presenceGone(let device, _):
            presence.removeValue(forKey: device)
            presenceReceivedAt.removeValue(forKey: device)
            preSuspensionOnlineDevices.remove(device)
            syncOnlineDevices()
        case .presenceMode(let mode):
            presenceMode = mode
            syncOnlineDevices()
        case .disconnected:
            connected = false
            presenceMode = RegistryPresenceMode()
            clearPostSuspensionPresenceGrace()
            syncOnlineDevices()
            doc.markDisconnected()
            config.trust?.registryLeft()
            config.e2e?.registryLeft()
        }
    }

    /// Every local write: re-project the overlay, schedule the snapshot, and
    /// wake the client to push the fresh batch.
    func afterLocalWrite() {
        project()
        saver?.poke()
        if let client {
            Task { await client.nudge() }
        }
    }

    /// The device group made this phone receive-only.
    var receiveOnly: Bool { config.trust?.isReceiveOnly == true }

    // MARK: Presence

    /// Recomputes `onlineDevices` from current receipt timestamps and grace
    /// state, writing the `@Observable` set ONLY on actual membership changes
    /// so steady-state heartbeat renewals never trigger SwiftUI redraws.
    private func syncOnlineDevices(now: Int64? = nil) {
        let now = now ?? clockMs()
        let ttl = activePresenceTtlMs
        var next = Set<String>()
        var nextExpiryMs: Int64?
        for (deviceId, received) in presenceReceivedAt {
            let expiresAt = received + ttl
            if now < expiresAt {
                next.insert(deviceId)
                nextExpiryMs = nextExpiryMs.map { min($0, expiresAt) } ?? expiresAt
            }
        }
        if let graceUntil = postSuspensionPresenceGraceUntil, now < graceUntil,
            !preSuspensionOnlineDevices.isEmpty
        {
            next.formUnion(preSuspensionOnlineDevices)
            nextExpiryMs = nextExpiryMs.map { min($0, graceUntil) } ?? graceUntil
        }
        if onlineDevices != next {
            onlineDevices = next
        }
        schedulePresenceExpiry(now: now, nextExpiryMs: nextExpiryMs)
    }

    /// Arms a single lightweight wake-up for the earliest peer TTL or
    /// post-suspension grace expiry while the live store is running.
    private func schedulePresenceExpiry(now: Int64, nextExpiryMs: Int64?) {
        presenceExpiryTask?.cancel()
        presenceExpiryTask = nil
        guard client != nil, let nextExpiryMs else { return }
        let delayMs = max(1, nextExpiryMs - now)
        presenceExpiryTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(delayMs))
            guard !Task.isCancelled, let self else { return }
            self.syncOnlineDevices()
        }
    }

    func deviceOnline(_ deviceId: String) -> Bool {
        // Subscribe SwiftUI / Observation callers to online membership transitions
        // while keeping exact real-time TTL evaluation against `clockMs()`.
        _ = onlineDevices
        let now = clockMs()
        if let received = presenceReceivedAt[deviceId], now - received < activePresenceTtlMs {
            return true
        }
        if let graceUntil = postSuspensionPresenceGraceUntil, now < graceUntil,
            preSuspensionOnlineDevices.contains(deviceId)
        {
            return true
        }
        return false
    }

    // MARK: Projection (rows → typed entities)

    func project(forceOnProject: Bool = false) {
        let devicesGen = doc.generation(of: "devices")
        if projectedGenerations["devices"] != devicesGen {
            projectedGenerations["devices"] = devicesGen
            let nextDevices = doc.overlayRows(kind: "devices").map { row in
                let f = row.fields
                let id = f["id"]?.stringValue ?? row.id
                return DeviceRow(
                    id: id,
                    name: f["name"]?.stringValue ?? id,
                    platform: f["platform"]?.stringValue ?? "",
                    lastSeenAt: f["lastSeenAt"]?.int64Value,
                    createdAt: f["createdAt"]?.int64Value)
            }.sorted { $0.name < $1.name }
            if devices != nextDevices {
                devices = nextDevices
            }
        }

        let spacesGen = doc.generation(of: "spaces")
        if projectedGenerations["spaces"] != spacesGen {
            projectedGenerations["spaces"] = spacesGen
            let nextSpaces = doc.overlayRows(kind: "spaces").compactMap { row -> Space? in
                let f = row.fields
                guard let deviceId = f["deviceId"]?.stringValue,
                    let path = f["path"]?.stringValue
                else { return nil }
                return Space(
                    id: f["id"]?.stringValue ?? row.id, deviceId: deviceId, path: path,
                    name: f["name"]?.stringValue,
                    gitDetected: f["gitDetected"]?.boolValue ?? false,
                    gitCheckedAt: f["gitCheckedAt"]?.int64Value,
                    checkoutId: f["checkoutId"]?.stringValue,
                    createdAt: f["createdAt"]?.int64Value ?? 0)
            }.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }  // creation order, id tiebreak
            if spaces != nextSpaces {
                spaces = nextSpaces
            }
        }

        var chatsChanged = false
        var chatsE2EChanged = false
        let chatsGen = doc.generation(of: "chats")
        if projectedGenerations["chats"] != chatsGen || projectedDeleting != deleting {
            projectedGenerations["chats"] = chatsGen
            projectedDeleting = deleting
            let nextChats = doc.overlayRows(kind: "chats").compactMap { row -> Chat? in
                let f = row.fields
                guard let deviceId = f["deviceId"]?.stringValue,
                    !deleting.contains(f["id"]?.stringValue ?? row.id)
                else { return nil }
                let child = SubagentProjection.decode(f["child"], as: ChildChat.self)
                // Don't promote a malformed child relation into the root list.
                if let rawChild = f["child"], rawChild != .null, child == nil { return nil }
                // Nor a workspace thread or memory pass whose marker this app
                // can't read: hidden, as the marker meant.
                let bot = SubagentProjection.decode(f["bot"], as: BotChatMarker.self)
                if let raw = f["bot"], raw != .null, bot == nil { return nil }
                let memory = SubagentProjection.decode(f["memory"], as: MemoryChatMarker.self)
                if let raw = f["memory"], raw != .null, memory == nil { return nil }
                // A session a workspace started; one this app can't read stays an
                // ordinary session, as it was before the field.
                let startedBy = SubagentProjection.decode(f["startedBy"], as: ChatStartedBy.self)
                var chatConfig: ChatConfig?
                if let c = f["config"]?.objectValue {
                    let computerUse = SubagentProjection.decode(
                        c["computerUse"], as: ChatComputerUseConfig.self)
                    chatConfig = ChatConfig(
                        harness: c["harness"]?.stringValue ?? "pi",
                        model: c["model"]?.stringValue,
                        reasoning: c["reasoning"]?.stringValue,
                        modelOptions: c["modelOptions"]?.objectValue ?? [:],
                        sandbox: c["sandbox"]?.stringValue,
                        computerUse: computerUse)
                }
                return Chat(
                    id: f["id"]?.stringValue ?? row.id, deviceId: deviceId,
                    title: f["title"]?.stringValue,
                    archived: f["archived"]?.boolValue ?? false,
                    cwd: f["cwd"]?.stringValue,
                    branch: f["branch"]?.stringValue,
                    checkoutId: f["checkoutId"]?.stringValue,
                    config: chatConfig,
                    lastMessagePreview: f["lastMessagePreview"]?.stringValue,
                    lastMessageAt: f["lastMessageAt"]?.int64Value,
                    createdAt: f["createdAt"]?.int64Value ?? 0,
                    spaceId: f["spaceId"]?.stringValue,
                    lastSeenAt: f["lastSeenAt"]?.int64Value,
                    child: child, bot: bot, memory: memory, startedBy: startedBy,
                    runtime: f["runtime"]?.stringValue,
                    e2e: f["e2e"]?.e2e,
                    encryptRequestedAt: f["encryptRequestedAt"]?.int64Value)
            }.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if chats != nextChats {
                let prevE2E = Dictionary(uniqueKeysWithValues: chats.compactMap { c in c.e2e.map { (c.id, $0) } })
                let nextE2E = Dictionary(uniqueKeysWithValues: nextChats.compactMap { c in c.e2e.map { (c.id, $0) } })
                chatsE2EChanged = prevE2E != nextE2E
                chats = nextChats
                cachedChatTree = nil
                chatsChanged = true
            }
            let encrypted = chats.filter(\.isEncrypted).map(\.id)
            if !encrypted.isEmpty { config.e2e?.noteEncrypted(encrypted) }
        }

        var sessionsChanged = false
        let sessionsGen = doc.generation(of: "sessions")
        if projectedGenerations["sessions"] != sessionsGen || chatsE2EChanged {
            projectedGenerations["sessions"] = sessionsGen
            var rows: [String: SessionRow] = [:]
            for row in doc.overlayRows(kind: "sessions") {
                guard let session = SessionRow(fields: row.fields) else { continue }
                rows[session.chatId] = session
            }
            if sessions != rows {
                sessions = rows
                sessionsChanged = true
            }
        }

        let workspacesChanged = projectWorkspaces()
        if forceOnProject || chatsChanged || sessionsChanged || workspacesChanged {
            onProject?()
        }
    }

    /// The `bots` rows and every record kind, each decoded only when its
    /// rows changed since the last projection (this runs on every frame).
    /// A row that doesn't decode is skipped, as `read_records` skips it.
    /// Returns whether `bots` or any `botRecords` field actually changed.
    private func projectWorkspaces() -> Bool {
        var changed = false
        if let rows = changedRecords("bots", as: Bot.self) {
            let next = rows.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if bots != next {
                bots = next
                changed = true
            }
        }
        var nextRecords = botRecords
        var recordsChanged = false
        var topicLeadChanged = false
        var historyChanged = false
        if let rows = changedRecords("botWork", as: BotWork.self) {
            let next = rows.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if nextRecords.work != next {
                nextRecords.work = next
                recordsChanged = true
                historyChanged = true
            }
        }
        if let rows = changedRecords("botRoutines", as: BotRoutine.self) {
            let next = rows.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if nextRecords.routines != next {
                nextRecords.routines = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botActivity", as: BotActivity.self) {
            let next = rows.sorted { ($0.at, $0.id) > ($1.at, $1.id) }
            if nextRecords.activity != next {
                nextRecords.activity = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botApprovals", as: BotApproval.self) {
            let next = rows.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if nextRecords.approvals != next {
                nextRecords.approvals = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botConnections", as: BotConnection.self) {
            let next = rows.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
            if nextRecords.connections != next {
                nextRecords.connections = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botInvites", as: BotInvite.self) {
            let next = rows.sorted {
                $0.createdAt != $1.createdAt ? $0.createdAt > $1.createdAt : $0.id < $1.id
            }
            if nextRecords.invites != next {
                nextRecords.invites = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botExchanges", as: BotExchange.self) {
            let next = rows.sorted { $0.askedAt != $1.askedAt ? $0.askedAt > $1.askedAt : $0.id < $1.id }
            if nextRecords.exchanges != next {
                nextRecords.exchanges = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botShortcuts", as: BotShortcut.self) {
            let next = rows.sorted { ($0.order, $0.createdAt, $0.id) < ($1.order, $1.createdAt, $1.id) }
            if nextRecords.shortcuts != next {
                nextRecords.shortcuts = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("memoryStores", as: MemoryStore.self) {
            let next = rows.sorted { $0.id < $1.id }
            if nextRecords.memoryStores != next {
                nextRecords.memoryStores = next
                recordsChanged = true
            }
        }
        if let rows = changedRecords("botSegments", as: BotSegment.self) {
            let next = rows.sorted { ($0.botId, $0.seq, $0.id) < ($1.botId, $1.seq, $1.id) }
            if nextRecords.segments != next {
                nextRecords.segments = next
                recordsChanged = true
                topicLeadChanged = true
                historyChanged = true
            }
        }
        if let rows = changedRecords("botDecisions", as: TopicDecision.self) {
            let next = rows.sorted { $0.at != $1.at ? $0.at > $1.at : $0.id < $1.id }
            if nextRecords.decisions != next {
                nextRecords.decisions = next
                recordsChanged = true
                topicLeadChanged = true
            }
        }
        if recordsChanged {
            botRecords = nextRecords
            if topicLeadChanged {
                topicLeadVersionCounter &+= 1
            }
            if historyChanged {
                historyVersion &+= 1
                latestHistorySnapshot = HistoryRecordsSnapshot(
                    version: historyVersion,
                    segments: nextRecords.segments,
                    work: nextRecords.work)
            }
            changed = true
        }
        return changed
    }

    @ObservationIgnored private let recordEncoder = JSONEncoder()
    @ObservationIgnored private let recordDecoder = JSONDecoder()

    /// `kind`'s rows decoded as `T`, or nil when they haven't changed since
    /// the last call. A row's fields are the record's serde JSON.
    private func changedRecords<T: Decodable>(_ kind: String, as type: T.Type) -> [T]? {
        let generation = doc.generation(of: kind)
        guard projectedGenerations[kind] != generation else { return nil }
        projectedGenerations[kind] = generation
        return doc.overlayRows(kind: kind).compactMap { row in
            var fields = row.fields
            if fields["id"] == nil { fields["id"] = .string(row.id) }
            guard let data = try? recordEncoder.encode(JSONValue.object(fields)) else { return nil }
            return try? recordDecoder.decode(T.self, from: data)
        }
    }

    // MARK: Device relay (folder browsing / direct host RPCs; the calls are in
    // WorkspaceStore+DeviceRelay.swift)

    @ObservationIgnored private var relayClients: [String: DeviceRelayClient] = [:]

    /// The host relay, one client per device. Used by the RPC wrappers and by
    /// features that manage their own calls (side chats).
    func relayClient(for deviceId: String) -> DeviceRelayClient {
        if let existing = relayClients[deviceId] { return existing }
        let client = DeviceRelayClient(deviceId: deviceId, config: config)
        relayClients[deviceId] = client
        return client
    }

    /// Injects a test relay client for `deviceId`.
    func setRelayClient(_ client: DeviceRelayClient, for deviceId: String) {
        relayClients[deviceId] = client
    }

    // MARK: Writes (viewer-device discipline → op batches)

    /// Mint a new chat onto a space (workspace_host.rs create_chat shape):
    /// a full-row upsert. The host = the space's owning device picks it up
    /// via the registry.
    ///
    /// `encrypted`: the new-session sheet's choice; nil follows the
    /// account's default (E2EKeyring.newChat decides whether it can be).
    @discardableResult
    func createChat(
        space: Space, config chatConfig: ChatConfig,
        branch: String? = nil, cwd: String? = nil, encrypted: Bool? = nil
    ) -> String {
        let chatId = UUID().uuidString.lowercased()
        var set: [String: JSONValue] = [
            "id": .string(chatId),
            "deviceId": .string(space.deviceId),
            "archived": .bool(false),
            "cwd": .string(cwd ?? space.path),
            "spaceId": .string(space.id),
            "createdAt": .int(nowMs()),
            // iOS builds through 0.2.0 (24) dial a chat's room only once its
            // row says roomGen 2 (docs/design/chat2-sync.md M2).
            "roomGen": .int(2),
        ]
        if let branch {
            set["branch"] = .string(branch)
        }
        if let cfg = JSONValue(encodable: chatConfig) {
            set["config"] = cfg
        }
        if let e2e = newChatE2E(chatId, on: space.deviceId, requested: encrypted) { set["e2e"] = e2e }
        doc.write(kind: "chats", id: chatId, op: .upsert, set: set)
        afterLocalWrite()
        return chatId
    }

    /// The `e2e` field a chat this phone creates on `host` starts with.
    private func newChatE2E(_ chatId: String, on host: String, requested: Bool?) -> JSONValue? {
        guard let field = config.e2e?.newChat(chatId, on: host, requested: requested) else { return nil }
        return JSONValue(encodable: field)
    }

    /// "Encrypt this chat" (§9.3 step 1): the owner field the chat's host
    /// converts it on; queued offline like every owner write.
    func requestEncryption(chatId: String) {
        updateChat(chatId, set: ["encryptRequestedAt": .int(nowMs())])
    }

    /// Cancel a request the host hasn't acted on.
    func cancelEncryptionRequest(chatId: String) {
        updateChat(chatId, set: ["encryptRequestedAt": .null])
    }

    /// Create a space. Preferred path: `Mutate {op:createSpace}` straight to
    /// the owning host over its relay (it applies the row to its own registry
    /// doc, functionally identical to the desktop's local mutate + sync).
    /// Fallback when the host is unreachable: a full-row upsert from here —
    /// creates are legal from any device; the owner stamps git on arrival.
    @discardableResult
    func createSpace(deviceId: String, path: String, gitDetected: Bool = false) async -> String {
        // Dedup on (device, path) like the desktop palette.
        if let existing = spaces.first(where: { $0.deviceId == deviceId && $0.path == path }) {
            return existing.id
        }
        let spaceId = UUID().uuidString.lowercased()
        struct OkReply: Decodable { var ok: Bool? }
        let params: [String: Any] = [
            "op": "createSpace",
            "spaceId": spaceId,
            "deviceId": deviceId,
            "path": path,
            "gitDetected": gitDetected,
        ]
        let viaHost: OkReply? = try? await relayClient(for: deviceId).call(method: "Mutate", params: params)
        if viaHost == nil {
            doc.write(
                kind: "spaces", id: spaceId, op: .upsert,
                set: [
                    "id": .string(spaceId),
                    "deviceId": .string(deviceId),
                    "path": .string(path),
                    "gitDetected": .bool(gitDetected),
                    "createdAt": .int(nowMs()),
                ])
        }
        afterLocalWrite()
        return spaceId
    }

    func setArchived(chatId: String, archived: Bool) {
        updateChat(chatId, set: ["archived": .bool(archived)])
    }

    /// Synced seen marker (LWW) matching desktop `mark_chat_seen`: no-op when
    /// the chat is not currently unseen (`lastMessageAt == nil` or
    /// `lastSeenAt >= lastMessageAt`), while retaining the monotonic guard.
    func markSeen(chatId: String) {
        guard let row = doc.overlayRow(kind: "chats", id: chatId) else { return }
        guard let lastMessageAt = row.fields["lastMessageAt"]?.int64Value else { return }
        let current = row.fields["lastSeenAt"]?.int64Value
        if let current, current >= lastMessageAt { return }
        let at = max(clockMs(), lastMessageAt)
        if let current, current >= at { return }
        doc.write(kind: "chats", id: chatId, op: .update, set: ["lastSeenAt": .int(at)])
        afterLocalWrite()
    }

    func rename(chatId: String, title: String) {
        updateChat(chatId, set: ["title": .string(title)])
    }

    /// Chat config is an LWW field on the chat row; the host reads it when
    /// dispatching the next run.
    func setChatConfig(chatId: String, config chatConfig: ChatConfig) {
        guard let value = JSONValue(encodable: chatConfig) else { return }
        updateChat(chatId, set: ["config": value])
    }

    /// Delete a session, desktop `delete_chat` order. The host is told
    /// FIRST (`Mutate deleteChat` over its relay): only the engine that
    /// receives the op purges its doc snapshot and interrupts + deletes the
    /// chat's subagent children — it finds them by looking up rows our
    /// tombstones would already have removed. Then the tombstones land here
    /// regardless (an offline host still loses the rows), children included,
    /// and a quick chat's scratch folder is removed. The host also stops the
    /// chat's own run and deletes its pi session file, as on the desktop.
    ///
    /// Returns a notice for a partial failure, nil when all went through.
    func deleteChat(_ chat: Chat, hostOnline: Bool) async -> String? {
        deleting.insert(chat.id)
        project()
        defer { deleting.remove(chat.id) }
        let host = relayClient(for: chat.deviceId)
        var hostReached = false
        if hostOnline {
            let reply: IgnoredReply? = try? await host.call(
                method: "Mutate", params: ["op": "deleteChat", "chatId": chat.id], timeoutSeconds: 8)
            hostReached = reply != nil
        }
        // The chat and every chat below it (subagents at any depth), with
        // their session rows, in one batch. A chat's tombstone is final
        // (`finalTombstoneKinds`): a run still writing brings none back.
        let ids = chatAndDescendants(chat.id, chats: chats.map { (id: $0.id, parent: $0.child?.parentChatId) })
        doc.deleteRows(ids.flatMap { [(kind: "chats", id: $0), (kind: "sessions", id: $0)] })
        afterLocalWrite()
        guard chat.isScratch, let cwd = chat.cwd else { return nil }
        guard hostReached else {
            return "The session was deleted, but its quick-chat folder stays on the device until it's back online."
        }
        do {
            let _: IgnoredReply = try await host.call(
                method: "DeleteScratchDir", params: ["chatId": chat.id, "path": cwd], timeoutSeconds: 15)
            return nil
        } catch {
            return
                "The session was deleted, but its quick-chat folder couldn't be removed: \(error.localizedDescription)"
        }
    }

    /// Quick chat (composer.rs first send): the host makes the chat's
    /// scratch folder, then the row is minted there without a project.
    func createQuickChat(deviceId: String, config chatConfig: ChatConfig, encrypted: Bool? = nil) async throws
        -> String
    {
        let chatId = UUID().uuidString.lowercased()
        let cwd = try await createScratchDir(deviceId: deviceId, chatId: chatId)
        createQuickChat(chatId: chatId, deviceId: deviceId, cwd: cwd, config: chatConfig, encrypted: encrypted)
        return chatId
    }

    /// Quick chat step 1: the host makes this chat's
    /// `…/cypher-scratch/<chatId>` folder and returns its path.
    private func createScratchDir(deviceId: String, chatId: String) async throws -> String {
        struct Reply: Decodable { var path: String }
        let reply: Reply = try await relayClient(for: deviceId)
            .call(method: "CreateScratchDir", params: ["chatId": chatId], timeoutSeconds: 20)
        return reply.path
    }

    /// Quick chat step 2: `createChat`'s full-row upsert without a project,
    /// under the id the scratch folder was made for.
    private func createQuickChat(
        chatId: String, deviceId: String, cwd: String, config chatConfig: ChatConfig, encrypted: Bool?
    ) {
        var set: [String: JSONValue] = [
            "id": .string(chatId),
            "deviceId": .string(deviceId),
            "archived": .bool(false),
            "cwd": .string(cwd),
            "createdAt": .int(nowMs()),
            "roomGen": .int(2),  // see createChat
        ]
        if let cfg = JSONValue(encodable: chatConfig) {
            set["config"] = cfg
        }
        if let e2e = newChatE2E(chatId, on: deviceId, requested: encrypted) { set["e2e"] = e2e }
        doc.write(kind: "chats", id: chatId, op: .upsert, set: set)
        afterLocalWrite()
    }

    /// Field sets are `update` ops — they NEVER create or revive rows (the
    /// old "never invent rows" discipline), so check the overlay row first.
    private func updateChat(_ chatId: String, set: [String: JSONValue]) {
        guard doc.rowExists(kind: "chats", id: chatId) else { return }
        doc.write(kind: "chats", id: chatId, op: .update, set: set)
        afterLocalWrite()
    }
}

/// `root`, then every chat whose parent chain (`child.parentChatId`) reaches
/// it, breadth first, each level in the order of `chats`
/// (protocol/vectors/chat-delete-v1.json; `chat_and_descendants` in
/// crates/proto/src/chat_tree.rs). `root` comes first even when `chats`
/// doesn't list it, and a parent cycle ends at the first chat met twice.
func chatAndDescendants(_ root: String, chats: [(id: String, parent: String?)]) -> [String] {
    var out = [root]
    var seen: Set<String> = [root]
    var next = 0
    while next < out.count {
        let parent = out[next]
        next += 1
        for chat in chats where chat.parent == parent && seen.insert(chat.id).inserted {
            out.append(chat.id)
        }
    }
    return out
}
