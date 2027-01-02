// Session doc mirror — transcript entries + the durable command queue for one
// chat (crates/doc/src/schema.rs), synced over the chat2 log relay
// (docs/design/chat2-sync.md; s2 is dead on mobile). A viewer device never writes
// message entries; it appends command ledger entries (rule 1) and lets the
// host drain them. Optimistic echo: pending sends render locally under their
// client-minted message id until the host writes the real entry with the
// same id.
//
// Every chat syncs through its chat2 room, whatever the registry row's
// `roomGen` says. The local doc is always the chat2 lineage; a cached pre-chat2
// snapshot is never read (unrelated Loro histories would duplicate every
// message).
//
// An encrypted chat (its row's `e2e` is on) syncs through `e2e1/{chatId}`
// instead, sealed by an E2ERoomCipher: the doc, the queue and every merge are
// the same; the cursor and the room ledger belong to the room they were read
// in, so a switch starts both over and keeps the doc (docs/design/
// e2e-chats.md §5.3). Without a key of the chat the store dials nothing and
// says so (`encryption == .locked`).
//
// The doc syncs whole, but `entries` is a window on its tail: a transcript
// opens on its last few messages and reads earlier pages as its reader
// scrolls back (`loadEarlier`), so a long session costs a few messages to
// open and to keep up to date, not its whole history.

import Foundation
import Loro
import Observation

@MainActor
@Observable
final class SessionStore {
    let chatId: String
    /// The chat's host device — nudge target for cold-host command drains.
    var hostDeviceId: String?
    /// The chat's workspace row as this phone shows it: what a send signs
    /// into launch records the chat lacks.
    @ObservationIgnored var row: () -> Chat? = { nil }
    private(set) var entries: [MessageEntry] = []
    @ObservationIgnored private var durableEntries: [MessageEntry] = []
    @ObservationIgnored private var durablePreviewCoverage: PreviewCoverage?
    @ObservationIgnored private var previewProjection = PreviewProjection()
    /// Bumped on every change to `entries` / `pendingSends`. The transcript's
    /// row builder memoizes on it, so a body re-eval that was triggered by
    /// something else (scrolling) costs O(1) instead of re-deriving every row.
    private(set) var revision: UInt64 = 0
    /// Whether this chat's transcript has already been revealed once.
    ///
    /// Lives on the store, not the view: the reveal gate is `@State`, so any
    /// re-creation of TranscriptView reset it to "hidden" and blanked an
    /// already-visible transcript until the settle loop finished. The store is
    /// cached per chat, so it outlives that churn.
    @ObservationIgnored var hasRevealed = false
    /// Transcript parse/row cache — store-owned so parses survive view
    /// churn, and prewarmed off-main whenever a projection lands so opening
    /// the chat never parses markdown inside the first body pass.
    @ObservationIgnored let transcriptCache = TranscriptBuilderCache()
    private(set) var connected = false
    /// Client-minted ids of sends the host hasn't materialized yet.
    private(set) var pendingSends: [PendingSend] = []
    /// Monotonic counter incremented whenever a local send (run, steer, or
    /// direct side-chat prompt) is successfully queued, so any mounted
    /// `TranscriptView` knows to re-pin and scroll to the new message even if
    /// triggered outside `ComposerView` (e.g. tablet sidebar shortcuts).
    private(set) var localSendSequence: UInt64 = 0
    /// Messages precede the loaded window: the transcript can page back.
    private(set) var hasEarlier = false
    /// The rounds above the loaded window, for the turn scrubber: it reaches
    /// every round of a long session without the messages between them.
    private(set) var earlierRounds: [TranscriptRound] = []
    /// The doc's prompts, read once and kept across projections.
    @ObservationIgnored private var outline = RoundOutline()
    /// The prompts above a long session's window are being read, after the
    /// window itself was shown.
    @ObservationIgnored private var outlineReading = false
    /// How many outline reads this store started (tests).
    @ObservationIgnored private(set) var outlineReads = 0
    /// The chat's named artifacts over the whole doc (ArtifactOutline.swift),
    /// and the shelf its cards and open pages read.
    @ObservationIgnored private var artifactOutline = ArtifactOutline()
    @ObservationIgnored private var artifactsReading = false
    @ObservationIgnored let artifactShelf = ArtifactShelf()
    /// The whole transcript a store fed through `setEntries` holds, of which
    /// `entries` is the window. Empty for a doc-backed store.
    @ObservationIgnored private(set) var fedEntries: [MessageEntry] = []
    @ObservationIgnored private var fed = false
    /// Where the window starts — an index into the doc's `messages` (or
    /// `fedEntries`); nil until a projection with messages fixes it. Ahead of
    /// `shownStart` while a requested page is on its way.
    @ObservationIgnored private var windowStart: Int?
    /// Where the published `entries` start.
    @ObservationIgnored private var shownStart = 0
    /// Transcripts on screen (`holdWindow`). With none the window follows the
    /// tail, so a store kept warm in the background stays a few messages; with one
    /// it only grows, so nothing drops off the top under a reader.
    @ObservationIgnored private var windowHolds = 0
    /// Questions this device answered whose part the host hasn't resolved
    /// yet: request id → the respondInput command id ("" over a direct
    /// transport). The panel retires on the tap instead of waiting out the
    /// host round trip; it comes back only if the answer never left this
    /// device (`reopenInput`). One the host turned down stays retired: what
    /// came of it is `sentOutcomeLine`.
    private(set) var answeredInputs: [String: String] = [:]
    /// Why an answered question came back — shown on the reopened panel.
    private(set) var inputAnswerFailure: String?
    /// Host outcomes of this chat's respondInput and interrupt commands
    /// (command id → status and resolution), read with each projection.
    private(set) var commandOutcomes: [String: CommandOutcome] = [:]
    /// The last answer or Stop queued from here (not over a direct
    /// transport, which has no ledger), until the next message: the
    /// surfaces show its host outcome (CommandOutcome).
    private(set) var lastSent: SentCommand?
    /// `lastSent` went out over `CommandOutcome.quietMs` ago: the
    /// composer's "Sending…" / "Stopping…" may show.
    private(set) var lastSentQuietOver = false
    @ObservationIgnored private var quietTask: Task<Void, Never>?
    /// The `planBodies` entries work pages read (`watchPlanBody`), by work
    /// id: a watched work id whose entry the doc lacks is absent. Read with
    /// each projection while any page watches, never otherwise.
    private(set) var planBodies: [String: WorkBodies] = [:]
    /// The chat's goal strip (docs/design/commands.md §3.8), from the doc.
    private(set) var goal: GoalStrip?
    /// Work pages on screen, per work id.
    @ObservationIgnored private var planBodyWatches: [String: Int] = [:]

    let doc = LoroDoc()
    /// The chat2 room cursor — the last server row seq folded into `doc`.
    /// Persisted WITH the snapshot in one atomic file (DocDisk.saveChat2, the
    /// C2 rule), so content and cursor can never diverge.
    @ObservationIgnored private(set) var cursor: UInt64 = 0
    /// `cursor` covers no row whose operations the doc parked (DocDisk's
    /// `.honest` sidecar): the room's cursor amnesty can skip refetching
    /// every row since the checkpoint. A fresh doc's cursor 0 claims nothing.
    @ObservationIgnored private var cursorHonest = true
    /// What the room provably holds (RoomLedger), saved beside the snapshot:
    /// after each catch-up, what the doc holds beyond it goes up again.
    @ObservationIgnored private var ledger = RoomLedger()
    /// Counter ranges imported only via ephemeral `FRAME.stream` (0x0c) deltas
    /// (W3-4), keyed by Loro peer. Excluded from `RoomHeal` while in memory so
    /// a transient reconnect during an active host stream never turns deferred
    /// ephemeral deltas into a durable `FRAME.push` from this viewer.
    @ObservationIgnored private var ephemeralSpans: [UInt64: [CounterSpan]] = [:]
    /// The room `cursor` and `ledger` belong to: `chat2`, or `e2e1` for an
    /// encrypted chat.
    @ObservationIgnored private(set) var room = "chat2"
    /// What this chat's encryption means for the transcript (the lock mark
    /// and the notices).
    private(set) var encryption: E2EChatState = .plain
    /// Sealed rows that didn't open since the store started.
    private(set) var unreadableRows = 0
    /// The chat's keys from its row's `e2e` field (E2EKeyCache); none in
    /// demo mode and tests that don't set it.
    @ObservationIgnored var keys: (E2ERowE2e) -> E2ERowKeys = { _ in .none }
    /// The chat2 room answered as an encrypted chat's stub before the row
    /// said so (a cold start).
    @ObservationIgnored private var stubbed = false
    @ObservationIgnored private var cipher: E2ERoomCipher?
    /// The disk snapshot has been read (`start`); the room waits for it.
    @ObservationIgnored private var hydrated = false
    /// Whether the room client may start (tests wait for it before changing
    /// the row under an open store).
    var isHydrated: Bool { hydrated }
    /// Whether this store currently wants a live `ChatRoomClient` socket.
    @ObservationIgnored private var wantsRoom = false
    /// Read-only view of whether the store currently wants a live room socket.
    var wantsRoomConnection: Bool { wantsRoom }
    /// Whether a live `ChatRoomClient` instance is currently active.
    var hasRoomClient: Bool { chatRoom != nil }
    /// Incremented on every `connectRoom()` or local write so an in-flight
    /// `disconnectRoom()` aborts if fresh room demand arrives while checking
    /// actor outbox state.
    @ObservationIgnored private var roomDemandGeneration: UInt64 = 0
    /// Called when the store transitions into wanting a live room socket (e.g.
    /// auto-connect on a local write while off-screen), so `AppModel` can arm
    /// idle disconnect if no screen is showing this chat.
    @ObservationIgnored var onRoomActivated: (() -> Void)?
    /// Called when either `ChatRoomClient`'s push queue or `pendingSends`
    /// drains to empty, so `AppModel` can disconnect an off-screen store whose
    /// idle grace already elapsed.
    @ObservationIgnored var onOutboxDrained: (() -> Void)?
    @ObservationIgnored private var initialProjectionDone = false
    @ObservationIgnored private var initialProjectionWaiters: [UUID: CheckedContinuation<Void, Never>] = [:]
    @ObservationIgnored private var stopped = false
    /// Local updates committed before the room client existed (while the
    /// snapshot hydrated or while disconnected), handed to it when it starts.
    @ObservationIgnored private var unsentLocalUpdates: [Data] = []
    /// Synchronously counts local Loro updates between `doc.commit()` and their
    /// handoff into `unsentLocalUpdates` or `chatRoom.enqueue(update:)`, so
    /// `hasUnpushedUpdates()` never observes a gap during the async hop.
    @ObservationIgnored private let inFlightLocalEnqueues = LocalUpdateCounter()
    /// The room is catching up: its rows land in a burst, shown at most
    /// every `catchUpProjectionInterval` rather than one projection each.
    @ObservationIgnored private var catchingUp = false
    @ObservationIgnored private var catchUpProjection: Task<Void, Never>?
    nonisolated static let catchUpProjectionInterval = Duration.seconds(1)
    private var chatRoom: ChatRoomClient?
    private var subscriptions: [Subscription] = []
    private let config: AppConfig
    private let transport: any WebSocketTransport
    private let clock: any RoomClock
    @ObservationIgnored private var started = false

    /// Demo mode: no room, entries driven externally.
    private let offline: Bool
    /// Demo hook: invoked instead of the command plane when offline.
    /// Offline demo turns: the prompt, whether it steers, and the comments it carries.
    @ObservationIgnored var demoResponder: ((String, Bool, [MessageComment]) -> Void)?
    /// Demo only: an answer was queued (the demo plays the host's side).
    @ObservationIgnored var demoInputAnswered: ((String) -> Void)?
    /// For a transcript that isn't a synced doc (a side chat, fed through
    /// `setEntries`): sends, stops and answers go straight to the host
    /// instead of the doc's command ledger. Returns whether it was accepted.
    @ObservationIgnored var directTransport: DirectTransport?

    struct DirectTransport {
        var send: (_ prompt: String, _ messageId: String) -> Bool
        var interrupt: () -> Bool
        var respondInput: (_ requestId: String, _ answers: [UserInputAnswer]) -> Bool
    }

    init(
        chatId: String, config: AppConfig, offline: Bool = false,
        transport: any WebSocketTransport = URLSessionWebSocketTransport(
            maximumMessageSize: URLSessionWebSocketTransport.roomMaximumMessageSize),
        clock: any RoomClock = SystemRoomClock()
    ) {
        self.chatId = chatId
        self.config = config
        self.offline = offline
        self.transport = transport
        self.clock = clock
        AttachmentImageCache.shared.configure(config: config)
    }

    // MARK: Attachments (uploads target the chat's host device)

    @ObservationIgnored private var hostRelay: (deviceId: String, client: DeviceRelayClient)?

    /// Chunked upload of one staged image to the host device; returns the
    /// durable absolute path on that device (what the refs trailer carries).
    func uploadAttachment(name: String, data: Data) async throws -> String {
        guard let hostDeviceId else { throw RelayError.hostOffline }
        let relay: DeviceRelayClient
        if let hostRelay, hostRelay.deviceId == hostDeviceId {
            relay = hostRelay.client
        } else {
            relay = DeviceRelayClient(deviceId: hostDeviceId, config: config)
            hostRelay = (hostDeviceId, relay)
        }
        return try await uploadAttachmentChunked(relay: relay, name: name, data: data)
    }

    // MARK: Lifecycle

    /// Demo-mode injection point (also used by SwiftUI previews and side
    /// chats): the whole transcript, windowed like a doc's.
    func setEntries(_ new: [MessageEntry]) {
        fed = true
        fedEntries = new
        publishFed()
    }

    private func publishFed() {
        let start = Self.windowStart(held: heldStart, count: fedEntries.count)
        windowStart = start
        setShownStart(start)
        let earlier = fedEntries[..<start].enumerated().compactMap { TranscriptRound.prompt($1, at: $0) }
        if earlierRounds != earlier { earlierRounds = earlier }
        let window = start > 0 ? Array(fedEntries[start...]) : fedEntries
        durableEntries = window
        entries = window
        artifactShelf.update(ArtifactOutline.of(fedEntries).pages)
        // Echoes whose real entry has landed are done.
        if !pendingSends.isEmpty {
            let ids = Set(window.map(\.id))
            pendingSends.removeAll { ids.contains($0.messageId) }
        }
        settleAnsweredInputs()
        revision &+= 1
        transcriptCache.prewarm(entries: entries)
    }

    // MARK: Window

    /// The messages a transcript opens with: the last few, so the first
    /// paint reads, parses and lays out little more than a screen. A window
    /// shorter than the screen reads the next page at once (TranscriptView).
    nonisolated static let openMessages = 5

    /// How many more messages each `loadEarlier` adds.
    nonisolated static let pageMessages = 40

    /// Where a window over `count` messages starts: the last few, or from
    /// `held` while a reader holds it — never fewer than it opens with, and
    /// back to the last few if the messages it started at are gone (a
    /// rewind).
    nonisolated static func windowStart(held: Int?, count: Int) -> Int {
        let tail = max(0, count - openMessages)
        guard let held, held < count else { return tail }
        return min(held, tail)
    }

    private var heldStart: Int? { windowHolds > 0 ? windowStart : nil }

    private func setShownStart(_ start: Int) {
        shownStart = start
        if hasEarlier != (start > 0) { hasEarlier = start > 0 }
    }

    /// Reads the page above the window; its entries land with the next
    /// projection. A no-op while a page is on its way, with nothing above,
    /// or with no transcript holding the window.
    func loadEarlier() {
        guard windowHolds > 0, let start = windowStart, start == shownStart, start > 0 else { return }
        windowStart = max(0, start - Self.pageMessages)
        readPage()
    }

    /// Reads the window down to message `index`: a jump to one of the
    /// `earlierRounds`.
    func loadEarlier(through index: Int) {
        guard windowHolds > 0, let start = windowStart, index < start else { return }
        windowStart = max(0, index)
        readPage()
    }

    /// Where entry `id` sits in the transcript (an index for
    /// `loadEarlier(through:)`): a search hit or a decision's message above
    /// the window. Reads the ids only.
    func messageIndex(of id: String) -> Int? {
        if fed { return fedEntries.firstIndex { $0.id == id } }
        let messages = doc.getList(id: "messages")
        for index in 0..<Int(messages.len()) {
            let item = messages.get(index: UInt32(index))
            if item?.asLoroMap()?.get(key: "id")?.asValue()?.stringValue == id { return index }
        }
        return nil
    }

    /// Demo rig (`-slow-pages`): how long a fed store's page takes to land,
    /// so it can land under a reader at rest.
    @ObservationIgnored var fedPageDelay: Duration?

    private func readPage() {
        if fed, let fedPageDelay {
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: fedPageDelay)
                self?.publishFed()
            }
        } else {
            refreshWindow()
        }
    }

    /// How many window refreshes (`publishFed` / `project`) were started by
    /// `refreshWindow` (tests).
    @ObservationIgnored private(set) var windowRefreshCount = 0

    /// True when the held window includes earlier pages (or fell behind new
    /// tail messages) and releasing the last hold needs to trim back to the tail.
    private var windowNeedsTailTrim: Bool {
        guard let start = windowStart else { return false }
        let count = fed ? fedEntries.count : Int(doc.getList(id: "messages").len())
        let tail = max(0, count - Self.openMessages)
        return start < tail || shownStart < tail
    }

    /// A transcript went on screen: until it lets go, the window only grows.
    func holdWindow() {
        windowHolds += 1
    }

    /// A transcript went away for good. With none left, the window follows
    /// the tail again and drops the pages its reader loaded — skipping the
    /// background projection when the window is already at the tail.
    func releaseWindow() {
        windowHolds = max(0, windowHolds - 1)
        if windowHolds == 0, windowNeedsTailTrim { refreshWindow() }
    }

    private func refreshWindow() {
        windowRefreshCount += 1
        if fed {
            publishFed()
        } else if started {
            project()
        }
    }

    @ObservationIgnored private var saver: DocSaver?

    /// Hydrates the local `DocDisk` snapshot and ledger into memory without
    /// dialing a `ChatRoomClient` WebSocket.
    func hydrate() {
        start(connectRoom: false)
    }

    /// Starts disk hydration and local-update tracking; dials the `ChatRoom`
    /// WebSocket only when `connectRoom` is true (or once `connectRoom()` or a
    /// local write activates it).
    func start(connectRoom: Bool = true) {
        guard !stopped, !offline else { return }
        if connectRoom {
            roomDemandGeneration &+= 1
        }
        let activated = connectRoom && !wantsRoom
        if connectRoom { wantsRoom = true }
        guard !started else {
            if connectRoom {
                connectIfReady()
                if activated { onRoomActivated?() }
            }
            return
        }
        started = true
        // Subscription BEFORE any connect: every local commit lands in the
        // client when it exists, or waits for it in `unsentLocalUpdates` and
        // auto-connects the room on demand; commits made before this are
        // covered by the first-contact full-log push (cursor 0 whenever no
        // client has ever acked — see connectIfReady).
        let counter = inFlightLocalEnqueues
        let localSub = doc.subscribeLocalUpdate { [weak self] update in
            let bytes = Data(update)
            counter.increment()
            Task { @MainActor [weak self] in
                guard let self, !self.stopped else {
                    counter.decrement()
                    return
                }
                self.roomDemandGeneration &+= 1
                if let room = self.chatRoom {
                    await room.enqueue(update: bytes)
                } else {
                    self.unsentLocalUpdates.append(bytes)
                    self.connectRoom()
                }
                counter.decrement()
                self.saver?.poke()
            }
        }
        subscriptions.append(localSub)
        if activated { onRoomActivated?() }
        // Local-first: the last-synced chat2 snapshot renders as soon as it
        // is read (even when the host device is offline); the join backfills
        // incrementally from its cursor. Read off the main thread: a long
        // session's snapshot is megabytes, and this runs as its screen opens.
        let doc = self.doc
        let chatId = self.chatId
        Task { @MainActor [weak self] in
            let (saved, ledger) = await Task.detached(priority: .userInitiated) {
                (DocDisk.loadChat2(into: doc, id: chatId), DocDisk.loadLedger(id: chatId))
            }.value
            guard let self, !self.stopped else { return }
            if let saved {
                self.cursor = saved.cursor
                self.cursorHonest = saved.honest
                self.room = saved.room
            }
            self.ledger = ledger.flatMap { $0.describes(self.room) ? $0 : nil } ?? RoomLedger(room: self.room)
            self.hydrated = true
            // Created only now: a save before the read would write a doc
            // missing its own history.
            self.saver = DocSaver { [weak self] in
                guard let self else { return }
                DocDisk.saveChat2Later(
                    doc: self.doc, id: self.chatId, cursor: self.cursor, honest: self.cursorHonest, room: self.room,
                    ledger: self.ledger)
            }
            if !self.unsentLocalUpdates.isEmpty {
                self.saver?.poke()
                let newlyActivated = !self.wantsRoom
                self.roomDemandGeneration &+= 1
                self.wantsRoom = true
                if newlyActivated { self.onRoomActivated?() }
            }
            if self.wantsRoom {
                self.connectIfReady()
            } else {
                self.refreshEncryptionState()
            }
            self.project()
        }
    }

    /// Idempotently activates the live `ChatRoom` WebSocket for this store.
    /// If disk hydration is still in flight, the socket dials as soon as
    /// hydration finishes.
    func connectRoom() {
        guard !stopped, !offline else { return }
        if !started {
            start(connectRoom: true)
            return
        }
        roomDemandGeneration &+= 1
        let newlyActivated = !wantsRoom
        wantsRoom = true
        connectIfReady()
        if newlyActivated { onRoomActivated?() }
    }

    /// Stops `ChatRoomClient` and `hostRelay` while preserving the hydrated
    /// in-memory `LoroDoc`, `entries`, `cursor`, `ledger`, and `saver` so
    /// reopening renders immediately and backfills only incremental rows.
    ///
    /// Refuses to disconnect (returning `false`) whenever unpushed local
    /// updates remain or fresh room demand arrived while checking actor state.
    @discardableResult
    func disconnectRoom() async -> Bool {
        guard !stopped else { return false }
        let generation = roomDemandGeneration
        guard !(await hasUnpushedUpdates()) else { return false }
        guard !stopped, roomDemandGeneration == generation, !hasLocalPendingWrites else { return false }
        if let chatRoom {
            let stoppedIdle = await chatRoom.stopIfIdle()
            guard stoppedIdle else { return false }
            guard !stopped, roomDemandGeneration == generation else {
                if self.chatRoom === chatRoom {
                    self.chatRoom = nil
                    self.cipher = nil
                    self.connected = false
                }
                if self.wantsRoom { self.connectIfReady() }
                return false
            }
            if self.chatRoom === chatRoom {
                self.chatRoom = nil
                self.cipher = nil
            }
        }
        wantsRoom = false
        if let relay = hostRelay?.client {
            Task { await relay.close() }
        }
        hostRelay = nil
        catchUpProjection?.cancel()
        catchUpProjection = nil
        catchingUp = false
        connected = false
        let hadPreview = previewProjection.displayed != nil || previewProjection.grant != nil
        previewProjection = PreviewProjection()
        if hadPreview {
            entries = durableEntries
            revision &+= 1
        }
        return true
    }

    /// Waits until disk hydration and the store's initial projection have
    /// completed (or the store is stopped / cancelled).
    func waitForInitialProjection() async {
        guard started, !stopped, !offline, !initialProjectionDone else { return }
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                if initialProjectionDone || stopped || Task.isCancelled {
                    continuation.resume()
                } else {
                    initialProjectionWaiters[id] = continuation
                }
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                self?.initialProjectionWaiters.removeValue(forKey: id)?.resume()
            }
        }
    }

    private func markInitialProjectionDone() {
        guard !initialProjectionDone else { return }
        initialProjectionDone = true
        let waiters = initialProjectionWaiters.values
        initialProjectionWaiters.removeAll()
        for waiter in waiters { waiter.resume() }
    }

    /// Updates `encryption` from the current row/key state without opening or
    /// resetting a room (used for snapshot-only warm stores).
    private func refreshEncryptionState() {
        switch roomChoice {
        case .locked: setEncryption(.locked)
        case .chat2: setEncryption(.plain)
        case .e2e1: setEncryption(.encrypted)
        }
    }

    /// Which room the chat syncs through now (§5.3).
    private var roomChoice: E2ERoomChoice {
        E2ERoomChoice.of(e2e: row()?.e2e, stubbed: stubbed, keys: keys)
    }

    /// The row or the key ring changed: dial the room it now names (a
    /// conversion switched, a key arrived, the stub was confirmed), or give
    /// the open cipher the keys the row now has.
    func reconsiderRoom() {
        guard started, hydrated, !stopped, !offline else { return }
        guard wantsRoom || chatRoom != nil else {
            refreshEncryptionState()
            return
        }
        let choice = roomChoice
        if case .e2e1(let keys) = choice, let cipher, chatRoom != nil, room == E2EEnvelope.room {
            if cipher.keys != keys { cipher.update(keys) }
            return
        }
        if chatRoom != nil, choice.room == room { return }
        if chatRoom == nil, choice == .locked {
            setEncryption(.locked)
            return
        }
        dropRoom()
        connectIfReady()
    }

    /// Stop the room client; its queue's ops stay in the doc, and the next
    /// room's heal sends whatever that room lacks.
    private func dropRoom() {
        if let chatRoom { Task { await chatRoom.stop() } }
        chatRoom = nil
        cipher = nil
        connected = false
    }

    private func setEncryption(_ state: E2EChatState) {
        if encryption != state { encryption = state }
    }

    /// The cursor and the ledger belong to the room they were read in: a
    /// new room starts both over (the doc is kept).
    private func enter(room next: String) {
        guard room != next else { return }
        roomLog.info("chat2 \(self.chatId, privacy: .public): syncing through \(next, privacy: .public) now")
        room = next
        cursor = 0
        cursorHonest = true
        ledger = RoomLedger(room: next)
        ephemeralSpans.removeAll()
        saver?.poke()
    }

    private func noteEphemeralSpans(_ spans: [UInt64: CounterSpan]) {
        for (peer, incoming) in spans where incoming.end > incoming.start {
            var list = ephemeralSpans[peer] ?? []
            list.append(incoming)
            list.sort { ($0.start, $0.end) < ($1.start, $1.end) }
            var merged: [CounterSpan] = []
            for span in list {
                if let last = merged.last, span.start <= last.end {
                    merged[merged.count - 1] = CounterSpan(start: last.start, end: max(last.end, span.end))
                } else {
                    merged.append(span)
                }
            }
            ephemeralSpans[peer] = merged
        }
    }

    private func pruneEphemeralSpans() {
        guard !ephemeralSpans.isEmpty else { return }
        let held = ledger.held()
        for peer in Array(ephemeralSpans.keys) {
            let covered = held[peer] ?? 0
            guard covered > 0 else { continue }
            let remaining = (ephemeralSpans[peer] ?? []).compactMap { span -> CounterSpan? in
                guard span.end > covered else { return nil }
                return CounterSpan(start: max(span.start, covered), end: span.end)
            }
            if remaining.isEmpty {
                ephemeralSpans.removeValue(forKey: peer)
            } else {
                ephemeralSpans[peer] = remaining
            }
        }
    }

    private func excludedEphemeralSpans() -> [[UInt64: CounterSpan]] {
        ephemeralSpans.flatMap { peer, spans in
            spans.map { [peer: $0] }
        }
    }

    /// Current peer visibility & ephemeral capability reported by the live room
    /// client (default when disconnected).
    func roomPeerState() async -> ChatPeerState {
        await chatRoom?.peerState ?? ChatPeerState()
    }

    /// Demo mode (`-demo-e2e`): show an encryption state without a room.
    func showEncryptionForDemo(_ state: E2EChatState) {
        guard offline else { return }
        setEncryption(state)
    }

    /// The chat's keys as its row now names them; nil when it isn't
    /// encrypted (any more).
    private func freshKeys() -> E2ERowKeys? {
        guard case .e2e1(let keys) = roomChoice else { return nil }
        return keys
    }

    private func connectIfReady() {
        guard started, hydrated, !stopped, !offline, wantsRoom, chatRoom == nil else { return }
        let choice = roomChoice
        let roomName: String
        switch choice {
        case .locked:
            setEncryption(.locked)
            return
        case .chat2:
            setEncryption(.plain)
            roomName = "chat2"
            cipher = nil
        case .e2e1(let keys):
            setEncryption(.encrypted)
            roomName = E2EEnvelope.room
            cipher = E2ERoomCipher(chatId: chatId, keys: keys) { @MainActor [weak self] in self?.freshKeys() }
        }
        enter(room: roomName)
        let cipher = self.cipher
        let delegate = ChatRoomClient.Delegate(
            cursor: { [weak self] in self?.cursor ?? 0 },
            cursorHonest: { [weak self] in self?.cursorHonest ?? false },
            containsFrontier: { [weak self] frontier in
                // Empty or encoded-empty frontiers are not proof of
                // containment. A present checkpoint may carry either form,
                // and fresh readers must fetch it rather than skip history.
                guard !frontier.isEmpty else { return false }
                guard let self,
                    let vv = try? VersionVector.decode(bytes: frontier)
                else { return false }
                guard !vv.toHashmap().isEmpty else { return false }
                return self.doc.oplogVv().includesVv(other: vv)
            },
            applyCheckpoint: { [weak self] bytes, seq in
                guard let doc = self?.doc else { return false }
                // Off the main thread: a long session's checkpoint is
                // megabytes, and importing it there froze the transcript.
                let parks = await Task.detached(priority: .userInitiated) {
                    (try? doc.importWith(bytes: bytes, origin: "remote"))?.parks
                }.value
                guard let self, let parks else { return false }
                if parks { self.cursorHonest = false }
                self.cursor = max(self.cursor, seq)
                self.project()
                self.saver?.poke()
                return true
            },
            applyRow: { [weak self] bytes, seq in
                guard let self else { return }
                // Malformed remote bytes cost the row, never the doc. The
                // cursor still advances: replaying a poison row forever is
                // the wedge class chat2 replaces.
                switch Result(catching: { try self.doc.importWith(bytes: bytes, origin: "remote") }) {
                case .success(let status):
                    if status.parks { self.cursorHonest = false }
                case .failure:
                    roomLog.warning("chat2 \(self.chatId, privacy: .public): row import failed; skipping row \(seq)")
                }
                self.cursor = max(self.cursor, seq)
                self.projectRow()
                self.saver?.poke()
            },
            applyEphemeral: { [weak self] bytes in
                guard let self else { return }
                // Ephemeral live streaming delta (W3-4): import idempotently
                // into the live in-memory doc for immediate display WITHOUT
                // advancing durable `cursor`, WITHOUT persisting cursor, and
                // WITHOUT touching `cursorHonest` or `ledger`.
                do {
                    _ = try self.doc.importWith(bytes: bytes, origin: "remote")
                } catch {
                    roomLog.warning(
                        "chat2 \(self.chatId, privacy: .public): ephemeral stream import failed; dropping delta")
                    return
                }
                if let spans = RoomLedger.spans(of: bytes) {
                    self.noteEphemeralSpans(spans)
                }
                self.projectRow()
            },
            advanceCursor: { [weak self] seq in
                guard let self else { return }
                self.cursor = max(self.cursor, seq)
                self.saver?.poke()
            },
            clampCursor: { [weak self] seq in
                guard let self else { return }
                // Back at the checkpoint, every row after it is fetched again.
                self.cursorHonest = true
                guard self.cursor != seq else { return }
                self.cursor = seq
                self.saver?.poke()
            },
            setCursor: { [weak self] seq in
                guard let self, self.cursor != seq else { return }
                self.cursor = seq
                self.saver?.poke()
            },
            event: { [weak self] event in self?.handle(event) },
            preview: { [weak self] data in
                guard let self else { return [] }
                let replies: [Data]
                if let data {
                    replies = self.previewProjection.receive(data, chatId: self.chatId)
                } else {
                    self.previewProjection.disconnect()
                    replies = []
                }
                self.entries = self.previewProjection.overlay(
                    self.durableEntries, coverage: self.durablePreviewCoverage)
                self.revision &+= 1
                return replies  // No saver, doc import, command, or status mutation.
            },
            previewRetry: { [weak self] in
                guard let self else { return nil }
                if self.previewProjection.expire() {
                    self.entries = self.previewProjection.overlay(
                        self.durableEntries, coverage: self.durablePreviewCoverage)
                    self.revision &+= 1
                }
                return self.previewProjection.retry(chatId: self.chatId, cursor: self.cursor)
            },
            ledgerRebase: { [weak self] state, frontier in
                guard let self else { return .max }
                self.ledger.rebase(
                    checkpointSeq: state.checkpointSize > 0 ? state.checkpointSeq : 0,
                    frontier: state.checkpointSize > 0 ? RoomLedger.vector(frontier) : [:],
                    headSeq: state.headSeq)
                self.pruneEphemeralSpans()
                self.saver?.poke()
                return self.ledger.through
            },
            ledgerNote: { [weak self] seq, bytes in
                guard let self else { return }
                self.ledger.note(seq: seq, spans: RoomLedger.spans(of: bytes) ?? [:])
                self.pruneEphemeralSpans()
                self.saver?.poke()
            },
            heal: { [weak self] queued in
                guard let self else { return [] }
                return RoomHeal.batches(
                    doc: self.doc, ledger: self.ledger, queued: queued, excluded: self.excludedEphemeralSpans())
            },
            skipRow: { [weak self] seq in
                guard let self else { return }
                self.cursor = max(self.cursor, seq)
                if let cipher, self.unreadableRows != cipher.unreadableRows {
                    self.unreadableRows = cipher.unreadableRows
                }
                self.saver?.poke()
            },
            stubbed: { [weak self] in
                guard let self, !self.stubbed else { return }
                self.stubbed = true
                self.dropRoom()
                self.reconsiderRoom()
            },
            outboxDrained: { [weak self] in
                self?.onOutboxDrained?()
            }
        )
        let client = ChatRoomClient(
            chatId: chatId, device: config.deviceId,
            urlProvider: { [config, chatId] in await config.chat2SocketURL(chatId: chatId, room: roomName) },
            checkpointRequest: { [config, chatId] in
                await config.chat2CheckpointRequest(chatId: chatId, room: roomName)
            },
            rowsRequest: { [config, chatId] after in
                await config.chat2RowsRequest(chatId: chatId, after: after, room: roomName)
            },
            pushRequest: { [config, chatId] batchId in
                await config.chat2PushRequest(chatId: chatId, batchId: batchId, room: roomName)
            },
            delegate: delegate, previewEnabled: config.streamPreviewEnabled, cipher: cipher,
            transport: transport, clock: clock)
        chatRoom = client
        let unsent = unsentLocalUpdates
        unsentLocalUpdates = []
        // Commits the push path never saw (made before the subscription: an
        // adopt's requeued commands, a doc's first ops; or queued in a
        // process that died before the ack) go up with the catch-up's heal,
        // ahead of these: the room ledger names everything the room lacks.
        if !unsent.isEmpty {
            let counter = inFlightLocalEnqueues
            counter.increment()
            Task {
                for update in unsent { await client.enqueue(update: update) }
                counter.decrement()
            }
        }
        Task { await client.start() }
    }

    /// Backgrounding hook: persist immediately.
    func flushToDisk() {
        saver?.flush()
        DocDisk.finishWrites()
    }

    /// Foreground hook: revive the room (see `ChatRoomClient.kick`), or dial it
    /// if it never started.
    func kickRoom(afterSuspension: Bool = false) {
        if afterSuspension, let relay = hostRelay?.client {
            Task { await relay.resetAfterSuspension() }
        }
        connectIfReady()
        guard let chatRoom else { return }
        Task { await chatRoom.kick(afterSuspension: afterSuspension) }
    }

    /// Synchronous main-actor check for locally queued sends or updates not
    /// yet handed to `ChatRoomClient`.
    var hasLocalPendingWrites: Bool {
        !pendingSends.isEmpty || !unsentLocalUpdates.isEmpty || inFlightLocalEnqueues.value > 0
    }

    /// Whether local commits are still waiting on the room (unacked pushes or
    /// unmaterialized sends) — stopping now would strand them, since the push
    /// queue doesn't survive the client.
    func hasUnpushedUpdates() async -> Bool {
        if hasLocalPendingWrites { return true }
        guard let chatRoom else { return false }
        return await chatRoom.hasPendingPushes
    }

    func stop() {
        stopped = true
        wantsRoom = false
        markInitialProjectionDone()
        subscriptions.removeAll()
        saver?.flush()
        catchUpProjection?.cancel()
        catchUpProjection = nil
        catchingUp = false
        if let chatRoom {
            Task { await chatRoom.stop() }
        }
        chatRoom = nil
        cipher = nil
        ephemeralSpans.removeAll()
        if let relay = hostRelay?.client {
            Task { await relay.close() }
        }
        hostRelay = nil
        connected = false
        previewProjection = PreviewProjection()
        entries = durableEntries
    }

    private func handle(_ event: ChatRoomEvent) {
        switch event {
        case .connected:
            connected = true
            project()
        case .disconnected:
            connected = false
        case .catchingUp(let value):
            catchingUp = value
            // Whatever landed since the last catch-up projection shows now.
            if !value, let pending = catchUpProjection {
                pending.cancel()
                catchUpProjection = nil
                project()
            }
        }
    }

    /// A remote row landed. Live, it shows at once. During a catch-up the
    /// rows land in a burst — hundreds when a long session reopens — and a
    /// projection each replayed the chat on screen row by row, with a
    /// re-layout and scroll per row: they show at most once an interval.
    private func projectRow() {
        guard catchingUp else {
            project()
            return
        }
        guard catchUpProjection == nil else { return }
        catchUpProjection = Task { @MainActor [weak self] in
            try? await Task.sleep(for: Self.catchUpProjectionInterval)
            guard let self, !Task.isCancelled else { return }
            self.catchUpProjection = nil
            self.project()
        }
    }

    // MARK: Projection

    /// In-flight guard + trailing re-run for the off-main projection below.
    @ObservationIgnored private var projecting = false
    @ObservationIgnored private var projectPending = false
    /// Test hook: how long each projection's background read takes at
    /// least, so a test can order it against the outline's own read.
    @ObservationIgnored var projectionPause: Duration?

    /// Re-derive `entries` from the window on the doc, off the main thread.
    ///
    /// The read and the decode are O(window), not O(transcript): messages are
    /// read one by one from the window's start, never through the whole doc's
    /// `getDeepValue()`, and the window's settled markdown is parsed in the
    /// same background task, so the rows assemble from memo hits. This runs on
    /// every remote update. Reading the doc from a background task is the
    /// access class the design already has: `ChatRoomClient` applies through
    /// main-actor closures, but the doc remains concurrently readable
    /// regardless; a read torn by an import is redone by the trailing re-run
    /// that import queues.
    ///
    /// Overlapping calls coalesce to a single trailing re-run — a streaming
    /// burst must not queue one projection per token.
    private func project() {
        guard !projecting else {
            projectPending = true
            return
        }
        projecting = true
        let doc = self.doc
        let held = heldStart
        let memo = transcriptCache.settledParses
        let outline = outlineReading ? nil : self.outline
        let artifacts = artifactsReading ? nil : self.artifactOutline
        let bodyIds = Set(planBodyWatches.keys)
        let pause = projectionPause
        Task { @MainActor [weak self] in
            let (read, bodies) = await Task.detached(priority: .userInitiated) {
                if let pause { try? await Task.sleep(for: pause) }
                let read = Self.readWindow(of: doc, held: held)
                // Up to a page of prompts inline; a long history's outline
                // must not hold up its first page (`readOutline`).
                let rounds = outline.flatMap {
                    Self.extendOutline($0, of: doc, to: read.start, steers: read.steers, limit: Self.pageMessages)
                }
                // The same for the artifacts (`readArtifacts`).
                let pages = artifacts.flatMap { ArtifactOutline.extend($0, of: doc, limit: Self.pageMessages) }
                let parses = TranscriptBuilderCache.parseSettled(read.entries, memo: memo)
                return ((read, rounds, parses, pages), Self.readPlanBodies(of: doc, ids: bodyIds))
            }.value
            guard let self else { return }
            self.projecting = false
            self.adoptPlanBodies(bodies, read: bodyIds)
            self.transcriptCache.adopt(read.2)
            self.adoptCommandOutcomes(read.0.inputOutcomes)
            let strip = GoalStrip.from(metaJSON: read.0.goal)
            if self.goal != strip { self.goal = strip }
            // A projection that started while a read was on its way (`nil`
            // captured) leaves the rounds to that read: it projects again when
            // it lands, and this one's re-run picks them up. Reading again
            // here instead started a read that its own re-run raced, over and
            // over, so the rounds could fail to land for many seconds (N7).
            if let rounds = read.1 {
                self.outline = rounds
                if self.earlierRounds != rounds.rounds { self.earlierRounds = rounds.rounds }
            } else if outline != nil, !self.outlineReading {
                self.readOutline(to: read.0.start, steers: read.0.steers)
            }
            if let pages = read.3 {
                self.artifactOutline = pages
                self.artifactShelf.update(pages.pages)
            } else if artifacts != nil, !self.artifactsReading {
                self.readArtifacts()
            }
            // A page requested meanwhile stays requested (the re-run below
            // reads it); without a reader the window is wherever the tail is.
            if self.windowHolds > 0, let start = self.windowStart {
                self.windowStart = min(start, read.0.start)
            } else {
                self.windowStart = read.0.start
            }
            self.setShownStart(read.0.start)
            self.apply(read.0.entries, coverage: read.0.coverage)
            if self.hydrated {
                self.markInitialProjectionDone()
            }
            if self.projectPending {
                self.projectPending = false
                self.project()
            }
        }
    }

    /// One projection's read of the doc.
    struct WindowRead {
        /// The window's entries, continuations joined.
        var entries: [MessageEntry]
        /// The index in `messages` the window starts at.
        var start: Int
        var coverage: PreviewCoverage?
        var inputOutcomes: [String: CommandOutcome]
        /// The messages steer commands sent.
        var steers: Set<String>
        /// The chat's goal as the host keeps it (`meta.goal`, JSON;
        /// docs/design/commands.md §3.1).
        var goal: String? = nil
    }

    /// The prompts among the doc's first `upTo` messages. A light read — a
    /// message's role, and a prompt's own fields — made once for the messages
    /// above the first window, then trimmed as the window grows over them.
    struct RoundOutline {
        var rounds: [TranscriptRound] = []
        var upTo = 0
    }

    /// Reads the prompts above the window off the main thread after the
    /// window itself is shown, then projects again to bring them up to where
    /// the window is by then. Outlining a long history takes longer than
    /// reading its last page (3,000 messages: ~100ms on the simulator).
    private func readOutline(to start: Int, steers: Set<String>) {
        outlineReading = true
        outlineReads += 1
        let doc = self.doc
        let outline = self.outline
        Task { @MainActor [weak self] in
            let read = await Task.detached(priority: .utility) {
                Self.extendOutline(outline, of: doc, to: start, steers: steers)
            }.value
            guard let self else { return }
            self.outlineReading = false
            if let read { self.outline = read }
            self.project()
        }
    }

    /// Reads a long history's artifacts off the main thread after the window
    /// is shown, like `readOutline`; later projections extend it from there.
    private func readArtifacts() {
        artifactsReading = true
        let doc = self.doc
        let outline = self.artifactOutline
        Task { @MainActor [weak self] in
            let read = await Task.detached(priority: .utility) {
                ArtifactOutline.extend(outline, of: doc)
            }.value
            guard let self else { return }
            self.artifactsReading = false
            if let read {
                self.artifactOutline = read
                self.artifactShelf.update(read.pages)
            }
            self.project()
        }
    }

    /// `outline` brought up to message `start` (trimmed when the window grew
    /// over it), or nil if that means reading more than `limit` messages.
    nonisolated static func extendOutline(
        _ outline: RoundOutline, of doc: LoroDoc, to start: Int, steers: Set<String>, limit: Int = .max
    ) -> RoundOutline? {
        let messages = doc.getList(id: "messages")
        var outline = outline
        if Int(messages.len()) < outline.upTo { outline = RoundOutline() }  // rewound into it
        if start < outline.upTo {
            outline.rounds.removeAll { ($0.messageIndex ?? 0) >= start }
        } else {
            guard start - outline.upTo <= limit else { return nil }
            outline.rounds += (outline.upTo..<start).compactMap { prompt(at: $0, in: messages, steers: steers) }
        }
        outline.upTo = start
        return outline
    }

    /// Decodes the window from `held` (see `windowStart(held:count:)`) to the
    /// end of the doc's `messages`.
    nonisolated static func readWindow(of doc: LoroDoc, held: Int?) -> WindowRead {
        let messages = doc.getList(id: "messages")
        let count = Int(messages.len())
        var start = windowStart(held: held, count: count)
        var raw = (start..<count).compactMap { message(at: $0, in: messages) }
        // A continuation joins its root, which an older doc can hold above
        // the page: reach back to it (current hosts write no continuations).
        var missing = Set(raw.compactMap(\.continuationOf)).subtracting(raw.map(\.id))
        var above: [MessageEntry] = []
        while !missing.isEmpty, start > 0 {
            start -= 1
            guard let entry = message(at: start, in: messages) else { continue }
            missing.remove(entry.id)
            above.append(entry)
        }
        raw.insert(contentsOf: above.reversed(), at: 0)
        let commands = doc.getList(id: "commands").getDeepValue().listValue ?? []
        let steers = steerMessageIDs(commands: commands)
        let meta = doc.getMap(id: "meta").getDeepValue().mapValue
        let marker = meta?["previewCoverage"]?.stringValue
        return WindowRead(
            entries: decodeEntries(raw, steers: steers), start: start,
            coverage: marker.flatMap { try? JSONDecoder().decode(PreviewCoverage.self, from: Data($0.utf8)) },
            inputOutcomes: inputCommandOutcomes(commands: commands), steers: steers,
            goal: meta?["goal"]?.stringValue)
    }

    nonisolated private static func message(at index: Int, in messages: LoroList) -> MessageEntry? {
        guard let item = messages.get(index: UInt32(index)) else { return nil }
        return (item.asLoroMap()?.getDeepValue() ?? item.asValue()).flatMap(entryFrom)
    }

    /// The round message `index` starts, reading a reply no further than its
    /// role.
    nonisolated private static func prompt(
        at index: Int, in messages: LoroList, steers: Set<String>
    ) -> TranscriptRound? {
        guard let map = messages.get(index: UInt32(index))?.asLoroMap(),
            map.get(key: "role")?.asValue()?.stringValue == MessageRole.user.rawValue,
            var entry = entryFrom(map.getDeepValue())
        else { return nil }
        entry.isSteer = steers.contains(entry.id)
        return TranscriptRound.prompt(entry, at: index)
    }

    private func apply(_ decoded: [MessageEntry], coverage: PreviewCoverage? = nil) {
        durableEntries = decoded
        durablePreviewCoverage = coverage
        entries = previewProjection.overlay(decoded, coverage: coverage)
        // Drop echoes the host has materialized.
        let hadPendingSends = !pendingSends.isEmpty
        let ids = Set(decoded.map(\.id))
        pendingSends.removeAll { ids.contains($0.messageId) }
        settleAnsweredInputs()
        revision &+= 1
        // If no transcript view is open, settle the parses now (off-main) so
        // the eventual open is memo hits all the way down.
        transcriptCache.prewarm(entries: entries)
        if hadPendingSends && pendingSends.isEmpty {
            onOutboxDrained?()
        }
    }

    /// Whole-doc decode. `nil` means the doc has no map root yet — leave the
    /// previous projection standing rather than blanking a live transcript.
    nonisolated static func decodeEntries(from doc: LoroDoc) -> [MessageEntry]? {
        guard let root = doc.getDeepValue().mapValue else { return nil }
        return decodeEntries(root: root)
    }

    nonisolated static func decodeEntries(root: [String: LoroValue]) -> [MessageEntry] {
        decodeEntries(
            (root["messages"]?.listValue ?? []).compactMap(entryFrom),
            commands: root["commands"]?.listValue ?? [])
    }

    /// Raw (unjoined) message entries as the transcript shows them.
    nonisolated static func decodeEntries(_ raw: [MessageEntry], commands: [LoroValue]) -> [MessageEntry] {
        decodeEntries(raw, steers: steerMessageIDs(commands: commands))
    }

    nonisolated private static func decodeEntries(_ raw: [MessageEntry], steers: Set<String>) -> [MessageEntry] {
        let marked = raw.map { entry in
            var entry = entry
            entry.isSteer = entry.role == .user && steers.contains(entry.id)
            return entry
        }
        return joinContinuations(marked)
    }

    /// The messages steer commands sent. Commands are append-only and sync
    /// with the transcript. Join explicit steer message IDs instead of
    /// guessing from timing/status, so the optimistic echo and a
    /// reopened/cross-device transcript agree. "applied" only means
    /// routed/queued, not consumed: don't expose it as a delivery receipt.
    /// Old messages without a matching ID stay normal.
    nonisolated static func steerMessageIDs(commands: [LoroValue]) -> Set<String> {
        Set(
            commands.compactMap { command -> String? in
                guard let command = command.mapValue,
                    command["kind"]?.stringValue == "steer",
                    let payload = command["payload"]?.mapValue,
                    payload["kind"]?.stringValue == "steer",
                    let id = payload["messageId"]?.stringValue, !id.isEmpty
                else { return nil }
                return id
            })
    }

    /// respondInput and interrupt commands: command id → host status and
    /// resolution.
    nonisolated static func inputCommandOutcomes(root: [String: LoroValue]) -> [String: CommandOutcome] {
        inputCommandOutcomes(commands: root["commands"]?.listValue ?? [])
    }

    nonisolated static func inputCommandOutcomes(commands: [LoroValue]) -> [String: CommandOutcome] {
        var outcomes: [String: CommandOutcome] = [:]
        for command in commands {
            guard let command = command.mapValue,
                let kind = command["kind"]?.stringValue, kind == "respondInput" || kind == "interrupt",
                let id = command["id"]?.stringValue,
                let status = command["status"]?.stringValue
            else { continue }
            outcomes[id] = CommandOutcome(status: status, resolution: command["resolution"]?.stringValue)
        }
        return outcomes
    }

    nonisolated static func entryFrom(_ value: LoroValue) -> MessageEntry? {
        guard let m = value.mapValue,
            let id = m["id"]?.stringValue,
            let roleStr = m["role"]?.stringValue,
            let role = MessageRole(rawValue: roleStr)
        else { return nil }
        let parts = (m["parts"]?.listValue ?? []).compactMap(partFrom)
        return MessageEntry(
            id: id, role: role, parts: parts,
            createdAt: m["createdAt"]?.i64Value ?? 0,
            deviceId: m["deviceId"]?.stringValue ?? "",
            status: m["status"]?.stringValue.flatMap(MessageStatus.init(rawValue:)),
            continuationOf: m["continuationOf"]?.stringValue,
            comments: MessageComment.list(fromJSON: m["comments"]?.jsonObject),
            models: (m["models"]?.listValue ?? []).compactMap { value -> AnsweredModel? in
                guard let model = value.mapValue?["model"]?.stringValue, !model.isEmpty else { return nil }
                return AnsweredModel(
                    model: model, requested: value.mapValue?["requested"]?.stringValue,
                    label: value.mapValue?["label"]?.stringValue)
            },
            // A malformed record costs only itself (salvage.rs
            // `recovery_from_json`): the prompt it rides still renders.
            recovery: m["recovery"].flatMap { record in
                guard let data = try? JSONSerialization.data(withJSONObject: record.jsonObject) else { return nil }
                return try? JSONDecoder().decode(ContextRecovery.self, from: data)
            },
            // Read the same way: a record this app can't read costs the card.
            turnChanges: m["turnChanges"].flatMap { record in
                guard let data = try? JSONSerialization.data(withJSONObject: record.jsonObject) else { return nil }
                return try? JSONDecoder().decode(TurnChanges.self, from: data)
            })
    }

    nonisolated private static func partFrom(_ value: LoroValue) -> MessagePart? {
        guard let m = value.mapValue,
            let id = m["id"]?.stringValue,
            let kind = m["kind"]?.stringValue
        else { return nil }
        switch kind {
        case "text":
            return .text(
                id: id, text: m["text"]?.stringValue ?? "",
                agentText: m["agentText"]?.stringValue)
        case "reasoning":
            return .reasoning(id: id, text: m["reasoning"]?.stringValue ?? "")
        case "tool":
            guard let callMap = m["call"]?.mapValue else { return nil }
            let tag = callMap["kind"]?.stringValue ?? "unknown"
            var fields: [String: AnyHashable] = [:]
            for (k, v) in callMap where k != "kind" {
                if let s = v.stringValue {
                    fields[k] = s
                } else if let b = v.boolValue {
                    fields[k] = b
                } else if let i = v.i64Value {
                    fields[k] = i
                } else if let list = v.listValue {
                    // ApplyPatch changes / Todo items: the values themselves
                    // (a todo item's `done` counts on its chip, TodoChip.swift).
                    fields[k] = list.map(\.hashableValue)
                }
            }
            // What an MCP or extension call kept of its input (the tool
            // catalogue's `keep` column; parts.rs `sanitize_tool_call`).
            var input: [String: KeptValue] = [:]
            if tag == "unknown" || tag == "mcp", let kept = callMap["input"]?.mapValue {
                input = kept.compactMapValues(KeptValue.init)
            }
            // A saved routine's card reads the routine from the call's answer
            // (the doc keeps a tool's first lines, not its input), and a plan
            // call's answer tells a refused one (an older build's, not
            // flagged an error) from the plan's card.
            if tag == "unknown", let name = callMap["name"]?.stringValue,
                ["save_routine", "propose_plan"].contains(name),
                let output = m["output"]?.stringValue
            {
                fields[SavedRoutine.outputField] = output
            }
            // isError presence IS the resolution marker (schema.rs:96).
            let isError = m["isError"]?.boolValue
            var call = RenderToolCall(tag: tag, fields: fields, input: input)
            if tag == "unknown", callMap["name"]?.stringValue == "subagent",
                let input = callMap["input"]?.mapValue,
                let agent = input["agent"]?.stringValue, !agent.isEmpty
            {
                // The chip's detail names the agent (tool catalogue `subagent`).
                call.fields["agent"] = String(agent.prefix(120))
                call.subagent = SubagentCallMetadata(
                    agent: String(agent.prefix(120)),
                    task: String((input["task"]?.stringValue ?? "").prefix(500)),
                    isAsync: input["async"]?.boolValue ?? false)
                call.progress = SubagentProjection.boundedProgress(m["progress"]?.stringValue)
            } else if isError == nil, call.isWaitTool, let rawProgress = m["progress"]?.stringValue {
                let firstLine =
                    rawProgress.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).first
                    .map(String.init) ?? rawProgress
                call.progress = String(firstLine.prefix(240))
            }
            if let record = m["permission"],
                let data = try? JSONSerialization.data(withJSONObject: record.jsonObject)
            {
                call.permission = try? JSONDecoder().decode(ToolPermission.self, from: data)
            }
            return .tool(
                id: id, call: call,
                isError: isError ?? false, resolved: isError != nil)
        case "input":
            var questions: [UserInputQuestion] = []
            if let list = m["questions"]?.listValue,
                let data = try? JSONSerialization.data(withJSONObject: list.map(\.jsonObject)),
                let decoded = try? JSONDecoder().decode([UserInputQuestion].self, from: data)
            {
                questions = decoded
            }
            var answers: [UserInputAnswer] = []
            if let list = m["answers"]?.listValue,
                let data = try? JSONSerialization.data(withJSONObject: list.map(\.jsonObject)),
                let decoded = try? JSONDecoder().decode([UserInputAnswer].self, from: data)
            {
                answers = decoded
            }
            return .input(
                id: id, requestId: id, questions: questions,
                resolved: m["resolved"]?.boolValue ?? false,
                answers: answers)
        case "error":
            return .error(id: id, message: m["message"]?.stringValue ?? "")
        case "post":
            // schema.rs: an unreadable source reads as unknown, the text stays.
            let from = m["from"]
                .flatMap { try? JSONSerialization.data(withJSONObject: $0.jsonObject) }
                .flatMap { try? JSONDecoder().decode(BotPost.self, from: $0) }
            return .post(id: id, text: m["text"]?.stringValue ?? "", from: from ?? .unknown)
        default:
            return nil
        }
    }

    /// schema.rs join_continuation_entries: concatenate continuation parts onto
    /// the root in list order; orphans surface standalone.
    nonisolated static func joinContinuations(_ raw: [MessageEntry]) -> [MessageEntry] {
        var roots: [MessageEntry] = []
        var index: [String: Int] = [:]
        for entry in raw {
            if let rootId = entry.continuationOf, let ix = index[rootId] {
                roots[ix].parts.append(contentsOf: entry.parts)
                for model in entry.models where !roots[ix].models.contains(model) {
                    roots[ix].models.append(model)
                }
            } else {
                index[entry.id] = roots.count
                roots.append(entry)
            }
        }
        return roots
    }

    /// The doc as an `@session` reference reads it (Mentions.swift), decoded
    /// off the main thread like `project()`.
    func referenceEntries() async -> [ReferenceEntry] {
        let doc = self.doc
        return await Task.detached(priority: .userInitiated) {
            guard let root = doc.getDeepValue().mapValue else { return [] }
            return SessionReferences.entries(root: root)
        }.value
    }

    // MARK: Plan bodies

    /// A work page showing `workId` reads its `planBodies` entry from here
    /// (docs/design/plan-body.md §5): read now, and again with every
    /// projection until `unwatchPlanBody`.
    func watchPlanBody(_ workId: String) {
        planBodyWatches[workId, default: 0] += 1
        refreshPlanBodies()
    }

    func unwatchPlanBody(_ workId: String) {
        let count = (planBodyWatches[workId] ?? 0) - 1
        planBodyWatches[workId] = count > 0 ? count : nil
        if count <= 0, planBodies[workId] != nil { planBodies[workId] = nil }
    }

    /// Read the watched entries now, on the caller's thread: one entry each,
    /// not the doc. Projections keep them current; a store fed through
    /// `setEntries` (demo) has none, so its writer calls this.
    func refreshPlanBodies() {
        let ids = Set(planBodyWatches.keys)
        adoptPlanBodies(Self.readPlanBodies(of: doc, ids: ids), read: ids)
    }

    /// `bodies` as read for `ids`: entries of watches that ended meanwhile
    /// are dropped, watches that began after the read keep what they have.
    private func adoptPlanBodies(_ bodies: [String: WorkBodies], read ids: Set<String>) {
        var next = planBodies.filter { planBodyWatches[$0.key] != nil && !ids.contains($0.key) }
        for (id, entry) in bodies where planBodyWatches[id] != nil { next[id] = entry }
        if next != planBodies { planBodies = next }
    }

    /// The doc's `planBodies[id]` for each of `ids` it holds (plan_bodies.rs
    /// `plan_body`): an entry that isn't a map, or parts that don't read,
    /// read as missing parts.
    nonisolated static func readPlanBodies(of doc: LoroDoc, ids: Set<String>) -> [String: WorkBodies] {
        guard !ids.isEmpty else { return [:] }
        let map = doc.getMap(id: "planBodies")
        var bodies: [String: WorkBodies] = [:]
        for id in ids {
            guard let item = map.get(key: id) else { continue }
            if let entry = item.asLoroMap() {
                bodies[id] = WorkBodies(entry.getDeepValue())
            } else {
                bodies[id] = item.asValue().map(WorkBodies.init) ?? WorkBodies()
            }
        }
        return bodies
    }

    // MARK: Derived

    var lastEntryId: String? { durableEntries.last?.id }

    /// The unresolved input request to surface in the question panel. One
    /// this device already answered is skipped: the answer is on its way.
    var openInputRequest: (entryId: String, requestId: String, questions: [UserInputQuestion])? {
        for entry in durableEntries.reversed() {
            for part in entry.parts.reversed() {
                // An empty question list can't be answered, so it must not take
                // the composer's place — leaving the user with no way to type.
                if case .input(_, let requestId, let questions, let resolved, _) = part,
                    !resolved, !questions.isEmpty, answeredInputs[requestId] == nil
                {
                    return (entry.id, requestId, questions)
                }
            }
        }
        return nil
    }

    /// Unresolved input request ids in the durable transcript.
    private var unresolvedInputIds: Set<String> {
        var ids = Set<String>()
        for entry in durableEntries {
            for part in entry.parts {
                if case .input(_, let requestId, _, false, _) = part { ids.insert(requestId) }
            }
        }
        return ids
    }

    /// Forget answers whose question resolved. One the host turned down
    /// stays answered here: the host is no longer waiting on it, and the
    /// surfaces say why (`sentOutcomeLine`) instead of asking again.
    private func settleAnsweredInputs() {
        guard !answeredInputs.isEmpty else { return }
        let open = unresolvedInputIds
        for requestId in answeredInputs.keys where !open.contains(requestId) {
            answeredInputs[requestId] = nil
        }
    }

    /// The last answer sent from here, as the cards show it
    /// (CommandOutcome.answer); nil when none was sent.
    var sentAnswerOutcome: AnswerOutcome? {
        guard case .answer(let requestId, let commandId) = lastSent else { return nil }
        return CommandOutcome.answer(
            commandOutcomes[commandId] ?? CommandOutcome(), resolved: !unresolvedInputIds.contains(requestId))
    }

    /// What came of the last answer or Stop sent from here, as the line by
    /// the composer: nil once it took effect. "Sending…" / "Stopping…" wait
    /// out `CommandOutcome.quietMs`; a refusal shows at once.
    var sentOutcomeLine: String? {
        switch lastSent {
        case nil: return nil
        case .answer:
            guard let outcome = sentAnswerOutcome else { return nil }
            return outcome == .sending && !lastSentQuietOver ? nil : outcome.text
        case .stop(let commandId):
            let outcome = CommandOutcome.stop(commandOutcomes[commandId] ?? CommandOutcome())
            return outcome == .stopping && !lastSentQuietOver ? nil : outcome.text
        }
    }

    /// The ledger's outcomes as the latest projection read them.
    func adoptCommandOutcomes(_ outcomes: [String: CommandOutcome]) {
        if commandOutcomes != outcomes { commandOutcomes = outcomes }
    }

    private func noteSent(_ sent: SentCommand?) {
        lastSent = sent
        lastSentQuietOver = false
        quietTask?.cancel()
        guard sent != nil else { return }
        quietTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(CommandOutcome.quietMs))
            guard !Task.isCancelled else { return }
            self?.lastSentQuietOver = true
        }
    }

    /// Bring an answered question's panel back, e.g. when its answer failed
    /// to leave this device.
    func reopenInput(_ requestId: String, reason: String) {
        guard answeredInputs.removeValue(forKey: requestId) != nil else { return }
        inputAnswerFailure = reason
    }

    // MARK: Command plane (ledger rule 1: append-only, own entries only)

    @discardableResult
    func sendRun(
        prompt: String, chat: Chat, attachments: [String] = [], agentPrompt: String? = nil,
        knownCommands: Set<String>? = nil
    ) -> Bool {
        guard !CommentPrompt.blocksSlash(prompt, hasComments: agentPrompt != nil, known: knownCommands)
        else { return false }
        if let directTransport { return sendDirect(prompt, isSteer: false, via: directTransport) }
        if offline {
            demoResponder?(prompt, false, MessageComment.fromAgentPrompt(agentPrompt ?? ""))
            localSendSequence &+= 1
            return true
        }
        let messageId = UUID().uuidString.lowercased()
        let request = RunRequest(
            prompt: prompt,
            harness: chat.config?.harness,
            model: chat.config?.model,
            reasoning: chat.config?.reasoning,
            modelOptions: chat.config?.modelOptions ?? [:],
            cwd: chat.cwd ?? "",
            sandbox: chat.config?.sandbox ?? "workspace-write",
            attachments: attachments)
        var payload: [String: Any] = [
            "kind": "run",
            "request": encodableJSON(request),
            "messageId": messageId,
        ]
        if let agentPrompt { payload["agentPrompt"] = agentPrompt }
        guard queueCommand(kind: "run", payload: payload) != nil else { return false }
        noteSent(nil)
        pendingSends.append(
            PendingSend(
                messageId: messageId, text: prompt, at: nowMs(),
                comments: MessageComment.fromAgentPrompt(agentPrompt ?? "")))
        revision &+= 1
        localSendSequence &+= 1
        return true
    }

    @discardableResult
    func sendSteer(prompt: String, agentPrompt: String? = nil, knownCommands: Set<String>? = nil) -> Bool {
        guard !CommentPrompt.blocksSlash(prompt, hasComments: agentPrompt != nil, known: knownCommands)
        else { return false }
        if let directTransport { return sendDirect(prompt, isSteer: true, via: directTransport) }
        if offline {
            demoResponder?(prompt, true, MessageComment.fromAgentPrompt(agentPrompt ?? ""))
            localSendSequence &+= 1
            return true
        }
        let messageId = UUID().uuidString.lowercased()
        var payload: [String: Any] = [
            "kind": "steer",
            "prompt": prompt,
            "messageId": messageId,
        ]
        if let agentPrompt { payload["agentPrompt"] = agentPrompt }
        guard queueCommand(kind: "steer", payload: payload) != nil else { return false }
        noteSent(nil)
        pendingSends.append(
            PendingSend(
                messageId: messageId, text: prompt, at: nowMs(), isSteer: true,
                comments: MessageComment.fromAgentPrompt(agentPrompt ?? "")))
        revision &+= 1
        localSendSequence &+= 1
        return true
    }

    @discardableResult
    func sendInterrupt() -> Bool {
        if let directTransport { return directTransport.interrupt() }
        guard let commandId = queueCommand(kind: "interrupt", payload: ["kind": "interrupt"]) else { return false }
        noteSent(.stop(commandId: commandId))
        return true
    }

    /// Answer a question; on success its panel retires immediately.
    @discardableResult
    func respondInput(requestId: String, answers: [UserInputAnswer]) -> Bool {
        // A second tap racing the retire must not queue a duplicate answer.
        guard answeredInputs[requestId] == nil else { return true }
        let commandId: String?
        if let directTransport {
            commandId = directTransport.respondInput(requestId, answers) ? "" : nil
        } else {
            commandId = queueCommand(
                kind: "respondInput",
                payload: [
                    "kind": "respondInput",
                    "requestId": requestId,
                    "answers": answers.map(encodableJSON),
                ])
        }
        guard let commandId else { return false }
        answeredInputs[requestId] = commandId
        if !commandId.isEmpty { noteSent(.answer(requestId: requestId, commandId: commandId)) }
        inputAnswerFailure = nil
        demoInputAnswered?(requestId)
        return true
    }

    /// A direct send, echoed optimistically like a queued one (the host's
    /// entry carries the same message id and replaces the echo).
    private func sendDirect(_ prompt: String, isSteer: Bool, via transport: DirectTransport) -> Bool {
        let messageId = UUID().uuidString.lowercased()
        guard transport.send(prompt, messageId) else { return false }
        pendingSends.append(PendingSend(messageId: messageId, text: prompt, at: nowMs(), isSteer: isSteer))
        revision &+= 1
        localSendSequence &+= 1
        return true
    }

    /// schema.rs queue_signed_command, field for field: signed when the
    /// phone is paired, so a host that only accepts paired devices runs it.
    /// Returns the command id.
    private func queueCommand(kind: String, payload: [String: Any]) -> String? {
        let commands = doc.getList(id: "commands")
        let id = UUID().uuidString.lowercased()
        let now = nowMs()
        var fields: [String: LoroValue] = [
            "id": .string(value: id),
            "kind": .string(value: kind),
            "payload": LoroValue.fromJSON(payload),
            "issuedBy": .string(value: config.deviceId),
            "issuedAt": .i64(value: now),
            "expiresAt": .i64(value: now + commandDefaultTtlMs),
            "status": .string(value: "pending"),
        ]
        if let turnId = lastEntryId {
            fields["basedOn"] = .map(value: [
                "turnId": .string(value: turnId),
                "frontier": .null,
            ])
        }
        fillLaunchRecords()
        let signingBytes = CommandSigning.signingBytes(
            chatId: chatId, fields: fields.mapValues(\.commandValue))
        if let sig = config.trust?.signCommand(signingBytes) {
            fields[CommandSigning.sigField] = .string(value: sig)
        }
        do {
            let map = try commands.pushContainer(child: LoroMap())
            for (key, value) in fields {
                try map.insert(key: key, v: value)
            }
            doc.commit()
        } catch { return nil }
        if started, !stopped, !offline {
            connectRoom()
        }
        nudgeHost()
        return id
    }

    // MARK: Launch records

    /// Sign `config` as how the chat's runs launch (doc_host `launch`): a
    /// host that only accepts paired devices takes the permission level from
    /// these, not from the row anyone can edit. Called when the user changes
    /// the chat's settings here.
    func recordLaunchConfig(_ config: ChatConfig) {
        appendLaunchRecord(kind: "config", value: Self.configValue(config))
    }

    /// Before a send: sign the host and settings this phone shows when the
    /// chat has no trusted record of them yet (a chat started here, or one
    /// from before records). An existing record is never overridden.
    private func fillLaunchRecords() {
        guard let chat = row() else { return }
        if !hasTrustedLaunchRecord(kind: "host") {
            var fields: [String: LoroValue] = ["host": .string(value: chat.deviceId)]
            if let cwd = chat.cwd { fields["cwd"] = .string(value: cwd) }
            appendLaunchRecord(kind: "host", fields: fields)
        }
        if let config = chat.config, !hasTrustedLaunchRecord(kind: "config") {
            appendLaunchRecord(kind: "config", value: Self.configValue(config))
        }
    }

    private static func configValue(_ config: ChatConfig) -> LoroValue {
        var config = config
        // The engine's config needs a level; the composer's default.
        if config.sandbox == nil { config.sandbox = "workspace-write" }
        return LoroValue.fromJSON(encodableJSON(config))
    }

    private func appendLaunchRecord(kind: String, value: LoroValue) {
        appendLaunchRecord(kind: kind, fields: [kind: value])
    }

    /// schema/launch.rs append_launch_record, field for field.
    private func appendLaunchRecord(kind: String, fields extra: [String: LoroValue]) {
        guard let trust = config.trust else { return }
        var fields = extra
        fields["kind"] = .string(value: kind)
        fields["at"] = .i64(value: nowMs())
        fields["signer"] = .string(value: config.deviceId)
        let bytes = CommandSigning.signingBytes(chatId: chatId, fields: fields.mapValues(\.commandValue))
        guard let sig = trust.signCommand(bytes) else { return }
        fields[CommandSigning.sigField] = .string(value: sig)
        do {
            let map = try doc.getList(id: "launch").pushContainer(child: LoroMap())
            for (key, value) in fields { try map.insert(key: key, v: value) }
            doc.commit()
            if started, !stopped, !offline {
                connectRoom()
            }
        } catch {}
    }

    private func hasTrustedLaunchRecord(kind: String) -> Bool {
        guard let trust = config.trust,
            case .list(let items) = doc.getList(id: "launch").getDeepValue()
        else { return false }
        return items.contains { item in
            guard case .map(let fields) = item, fields["kind"]?.stringValue == kind,
                let signer = fields["signer"]?.stringValue,
                let sig = fields[CommandSigning.sigField]?.stringValue
            else { return false }
            let bytes = CommandSigning.signingBytes(chatId: chatId, fields: fields.mapValues(\.commandValue))
            return trust.trustsRecord(signer: signer, signingBytes: bytes, sig: sig)
        }
    }

    /// Durable-nudge the host device so a cold host opens the doc and drains
    /// (doc_host.rs nudge_remote_host). Fire-and-forget; the command is
    /// durable in the doc regardless.
    private func nudgeHost() {
        guard let hostDeviceId else { return }
        Task { [config, chatId] in
            await config.nudge(deviceId: hostDeviceId, chatId: chatId)
        }
    }
}

private final class LocalUpdateCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0

    var value: Int { lock.withLock { count } }

    func increment() {
        lock.withLock { count += 1 }
    }

    func decrement() {
        lock.withLock { count = max(0, count - 1) }
    }
}

private func encodableJSON<T: Encodable>(_ value: T) -> Any {
    guard let data = try? JSONEncoder().encode(value),
        let obj = try? JSONSerialization.jsonObject(with: data)
    else { return [:] }
    return obj
}
