// Registry room client — a Swift port of crates/sync/src/registry.rs, the
// text-frame sibling of ChatRoomClient. JSON text frames over one WebSocket
// to /registry/{orgId}/ws:
// hello/cursor handshake, push/ack for pending op batches, merged-row
// broadcasts, presence beats, probe/redial liveness, reconnect with backoff.
//
// The client owns no row semantics: everything applies through the
// WorkspaceStore's RegistryDoc on the main actor (the Swift stand-in for the
// Rust side's doc mutex). Delivery is awaited in the receive loop, so frame
// order is preserved — the server sends the rows broadcast BEFORE the ack for
// your own push (apply rows, then retire the pending batch).
//
// Liveness discipline (shared with the desktop's registry client): the text
// "ping" elicits a runtime auto-pong that proves NOTHING about the DO, so
// room health is judged only by protocol frames — a probe
// unanswered past its deadline tears the session down for a fresh dial.

import Foundation
import os

/// Connection-derived presence mode negotiated on the live registry session
/// (`hello.caps: ["conn_presence"]`, W3-5).
struct RegistryPresenceMode: Equatable, Sendable {
    /// True while connected to a Wave 3 room that answered `connPresence: true`.
    /// False while disconnected or against an older Edge.
    var connPresence = false
    /// True while any other connected peer lacks `conn_presence`, or while
    /// disconnected / talking to an older Edge.
    var legacyPeers = true

    /// True iff connection-derived presence is actively relaxing beat and
    /// freshness timers (120s beat / 180s safety TTL): requires a Wave 3 room
    /// AND no legacy peers connected.
    var isRelaxed: Bool { connPresence && !legacyPeers }
}

enum RegistryEvent: Sendable {
    /// The hello's `state` answer (also a late duplicate — applying twice is
    /// harmless and simpler than special-casing).
    case state(seq: UInt64, full: Bool, gcFloor: UInt64, rows: [RegistryRow], presence: [String: Int64])
    /// Joined (or re-joined); the state above has been delivered first.
    case connected
    /// Merged full rows for every touched row (our own op may have lost LWW —
    /// the merged row is the truth to display).
    case rows(seq: UInt64, rows: [RegistryRow])
    /// Our push landed: retire the batch; `seq` advances the cursor.
    case ack(batch: String, seq: UInt64, applied: UInt64)
    /// A remote device's presence beat.
    case presence(device: String, at: Int64)
    /// A remote device's last ready socket closed (`conn_presence`, W3-5).
    case presenceGone(device: String, at: Int64)
    /// The session's `conn_presence` / `legacyPeers` mode changed (W3-5).
    case presenceMode(RegistryPresenceMode)
    /// The connection dropped; unacked batches become pushable again.
    case disconnected
    /// The room reported the user's trust chain length: in the join's
    /// `state` (delivered after `.connected`) or pushed after an append. A
    /// hint only — DeviceTrustStore still reads and verifies the chain. A
    /// session that never sends this is on a Worker without chain-head
    /// pushes (T1, docs/design/do-cost.md). `e2e`: the TrustRoom's key head
    /// (docs/design/e2e-chats.md §3.9), when the room knows it.
    case trust(length: UInt64, e2e: E2EHead?)
    /// The devices that said hello in the last 90 days and what they
    /// declared (`state.clients`, sent to an `e2e1` hello): the readiness
    /// rule's input (§8.2).
    case clients([E2EReadinessInput.Client])
}

enum RegistryNotifyError: Error, Equatable, Sendable {
    /// Socket is not joined, stopped, or the server did not advertise `notify`.
    case unavailable
    /// Socket dropped or was replaced while the request was in flight.
    case disconnected
    /// No `notified` reply arrived before the timeout.
    case timedOut
    /// Invalid `path` or `body` (must be a JSON object <= 16 KiB).
    case invalidBody
    /// Sending the `notify` frame failed on the socket.
    case sendFailed
}

actor RegistryClient {
    // Constants mirrored from crates/sync/src/registry.rs; the socket
    // timings shared with the chat client live in RoomSocketLifecycle.Timing.
    static let presenceIntervalNs: UInt64 = 15_000_000_000
    /// Relaxed safety presence beat cadence when `conn_presence` is active,
    /// no legacy peers are connected, and no active foreground chat lease
    /// needs 15s renewal (W3-5).
    static let relaxedPresenceIntervalNs: UInt64 = 120_000_000_000
    /// Legacy peer presence freshness TTL (3 missed 15s beats).
    static let presenceTtlNs: UInt64 = 45_000_000_000
    /// Safety TTL for peer presence when `conn_presence` is active without
    /// legacy peers (W3-5: 120s safety beats, immediate offline on `presence_gone`,
    /// 180s fallback ceiling).
    static let connPresenceTtlNs: UInt64 = 180_000_000_000
    static let maxHttpPullBytes = 8 * 1024 * 1024
    static let maxNotifyBodyBytes = 16_384

    /// MainActor-isolated bridge to the store's RegistryDoc.
    struct Delegate: Sendable {
        var helloCursor: @MainActor @Sendable () -> UInt64?
        var takePushable: @MainActor @Sendable () -> [RegistryPendingBatch]
        /// Clear HTTP in-flight marks after a transient request failure so
        /// the next poll can safely retry the same batch.
        var resetPushable: @MainActor @Sendable () -> Void
        var acknowledge: @MainActor @Sendable (String, UInt64) -> Void
        var event: @MainActor @Sendable (RegistryEvent) -> Void
        /// The viewport's periodic activity refresh, to ride the presence beat.
        /// That beat already goes to this same room every 15s and bills 20:1,
        /// so carrying the refresh is free; the identical report over HTTP cost
        /// a whole billable request. `nil` = nothing to refresh.
        var pendingActivity: @MainActor @Sendable () -> ActivityReport? = { nil }
    }

    private let device: String
    private let urlProvider: @Sendable () async -> URL?
    private let rowsRequest: @Sendable (UInt64?) async -> URLRequest?
    private let pushRequest: @Sendable () async -> URLRequest?
    private let delegate: Delegate
    private let life: RoomSocketLifecycle<RegistryClient>
    private struct PendingNotify {
        let gen: Int
        let continuation: CheckedContinuation<(Int, Data), Error>
        var timeoutTask: Task<Void, Never>?
    }
    private var pendingNotifies: [String: PendingNotify] = [:]
    private var serverSupportsNotify = false
    /// Negotiated `conn_presence` / `legacyPeers` mode on the active session.
    private(set) var presenceMode = RegistryPresenceMode()
    /// Peer presence received on the active session (`device -> (sender at ms, local clock ns)`).
    private var peerPresence: [String: (at: Int64, receivedAt: UInt64)] = [:]
    /// Local clock instant (`life.clock.now()`) of the last outbound presence beat.
    private var lastPresenceSentAt: UInt64?
    /// Last `ActivityReport` carried on a presence beat over the current socket.
    private var lastSentActivity: ActivityReport?

    /// Active peer freshness TTL (`180s` when `conn_presence` is relaxed, `45s` otherwise).
    var activePresenceTtlNs: UInt64 {
        presenceMode.isRelaxed ? Self.connPresenceTtlNs : Self.presenceTtlNs
    }

    /// Live remote peers within `activePresenceTtlNs` (`device -> sender at ms`).
    var livePresence: [String: Int64] {
        let now = life.clock.now()
        let ttl = activePresenceTtlNs
        var out: [String: Int64] = [:]
        for (device, entry) in peerPresence where now >= entry.receivedAt && now - entry.receivedAt < ttl {
            out[device] = entry.at
        }
        return out
    }

    /// True iff `deviceId` has live presence within `activePresenceTtlNs`.
    func isPeerOnline(_ deviceId: String) -> Bool {
        guard let entry = peerPresence[deviceId] else { return false }
        let now = life.clock.now()
        return now >= entry.receivedAt && now - entry.receivedAt < activePresenceTtlNs
    }

    private struct HTTPPull: Decodable {
        let seq: UInt64
        let full: Bool
        let gcFloor: UInt64
        let rows: [RegistryRow]
        let presence: [String: Int64]
    }

    private struct PushBody: Encodable {
        let batch: String
        let ops: [RegistryOp]
    }

    private struct HTTPAck: Decodable {
        let batch: String
        let seq: UInt64
    }

    init(
        device: String,
        urlProvider: @escaping @Sendable () async -> URL?,
        rowsRequest: @escaping @Sendable (UInt64?) async -> URLRequest?,
        pushRequest: @escaping @Sendable () async -> URLRequest?,
        delegate: Delegate,
        transport: any WebSocketTransport = URLSessionWebSocketTransport(),
        clock: any RoomClock = SystemRoomClock()
    ) {
        self.device = device
        self.urlProvider = urlProvider
        self.rowsRequest = rowsRequest
        self.pushRequest = pushRequest
        self.delegate = delegate
        life = RoomSocketLifecycle(
            transport: transport, clock: clock,
            hooks: .init(
                label: "registry",
                wake: { client, wake, gen in await client.lifecycle(wake, gen: gen) },
                probe: { client in await client.send(ProbeFrame()) },
                disconnected: { client in
                    await client.resetSessionState()
                    await client.delegate.event(.disconnected)
                },
                timers: [RegistryClient.presenceIntervalNs]))
    }

    // MARK: Lifecycle

    func start() {
        life.start(owner: self)
        connect()
    }

    /// Routes the lifecycle's wake-ups: socket frames, failures and timers.
    private func lifecycle(_ wake: RoomSocketWake, gen: Int) async {
        switch wake {
        case .message(let message): await handleInbound(message, gen: gen)
        case .failed: await failSession(gen: gen)
        case .ping: await life.pingTick(gen: gen, owner: self)
        case .liveness: await life.livenessTick(gen: gen, owner: self)
        case .reconnect: if gen == life.generation { connect() }
        case .reconnectGrace: await life.reconnectGraceExpired(gen: gen, owner: self)
        case .timer: await presenceTick(gen: gen)
        case .poll: if life.shouldPoll { await pullSync() }
        // A registry that never synced has nothing to show: pull beside the dial.
        case .startPoll: if life.shouldPoll, await delegate.helloCursor() == nil { await pullSync() }
        }
    }

    /// HTTPS fallback: POST pending LWW batches, then GET the server delta.
    /// The response uses the same JSON state semantics as the WebSocket hello.
    func pullSync() async {
        guard !life.closed else { return }
        let batches = await delegate.takePushable()
        for batch in batches {
            guard var request = await pushRequest() else { break }
            guard let bytes = try? JSONEncoder().encode(PushBody(batch: batch.batch, ops: batch.ops)) else {
                break
            }
            request.httpBody = bytes
            guard let (data, response) = try? await URLSession.shared.data(for: request),
                let http = response as? HTTPURLResponse
            else {
                await delegate.resetPushable()
                break
            }
            if http.statusCode != 200 {
                await delegate.resetPushable()
                break
            }
            guard let ack = try? JSONDecoder().decode(HTTPAck.self, from: data) else {
                await delegate.resetPushable()
                break
            }
            await delegate.acknowledge(ack.batch, ack.seq)
        }
        guard let request = await rowsRequest(await delegate.helloCursor()),
            let (data, response) = try? await URLSession.shared.data(for: request),
            data.count <= RegistryClient.maxHttpPullBytes,
            (response as? HTTPURLResponse)?.statusCode == 200,
            let frame = try? JSONDecoder().decode(HTTPPull.self, from: data)
        else { return }
        await delegate.event(
            .state(
                seq: frame.seq, full: frame.full,
                gcFloor: frame.gcFloor, rows: frame.rows,
                presence: frame.presence))
    }

    func stop() {
        resetSessionState()
        life.stop()
    }

    /// Send a notification `event` or `activity` report over the joined
    /// registry socket when the Worker negotiated `notify` (N2,
    /// docs/design/do-cost.md). Fails immediately when disconnected, when the
    /// server did not advertise `notify: true`, or if the socket drops
    /// mid-flight so the caller can fall back to HTTP.
    func notify(path: String, body: Data, timeout: Duration = .seconds(5)) async throws -> (Int, Data) {
        guard !life.closed, life.joined, serverSupportsNotify, let socket = life.socket else {
            throw RegistryNotifyError.unavailable
        }
        guard path == "event" || path == "activity",
            body.count <= Self.maxNotifyBodyBytes,
            let parsed = try? JSONDecoder().decode(JSONValue.self, from: body),
            case .object = parsed
        else {
            throw RegistryNotifyError.invalidBody
        }
        let id = UUID().uuidString.lowercased()
        let frame = NotifyFrame(id: id, path: path, body: parsed)
        guard let encoded = try? JSONEncoder().encode(frame),
            let text = String(data: encoded, encoding: .utf8)
        else {
            throw RegistryNotifyError.invalidBody
        }
        let gen = life.generation
        let timeoutNs = Self.nanoseconds(for: timeout)
        let clock = life.clock
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                    return
                }
                let timeoutTask = Task { [weak self] in
                    await clock.sleep(nanoseconds: timeoutNs, for: .notifyTimeout)
                    guard !Task.isCancelled else { return }
                    await self?.failNotify(id: id, error: RegistryNotifyError.timedOut)
                }
                pendingNotifies[id] = PendingNotify(gen: gen, continuation: continuation, timeoutTask: timeoutTask)
                Task { [weak self] in
                    do {
                        try await socket.send(.string(text))
                    } catch {
                        await self?.failNotify(id: id, error: RegistryNotifyError.sendFailed)
                    }
                }
            }
        } onCancel: {
            Task { [weak self] in
                await self?.failNotify(id: id, error: CancellationError())
            }
        }
    }

    private func resolveNotify(id: String, status: Int, body: Data) {
        guard let pending = pendingNotifies.removeValue(forKey: id) else { return }
        pending.timeoutTask?.cancel()
        pending.continuation.resume(returning: (status, body))
    }

    private func failNotify(id: String, error: Error) {
        guard let pending = pendingNotifies.removeValue(forKey: id) else { return }
        pending.timeoutTask?.cancel()
        pending.continuation.resume(throwing: error)
    }

    private func failPendingNotifies(_ error: Error = RegistryNotifyError.disconnected) {
        serverSupportsNotify = false
        let pending = pendingNotifies
        pendingNotifies.removeAll()
        for entry in pending.values {
            entry.timeoutTask?.cancel()
            entry.continuation.resume(throwing: error)
        }
    }

    private func resetSessionState() {
        failPendingNotifies()
        presenceMode = RegistryPresenceMode()
        peerPresence.removeAll()
        lastPresenceSentAt = nil
        lastSentActivity = nil
    }

    private func failSession(gen: Int) async {
        if gen == life.generation {
            resetSessionState()
        }
        await life.fail(gen: gen, owner: self)
    }

    private static func nanoseconds(for duration: Duration) -> UInt64 {
        let (seconds, attoseconds) = duration.components
        if seconds < 0 { return 0 }
        let secNs = UInt64(seconds).multipliedReportingOverflow(by: 1_000_000_000)
        if secNs.overflow { return .max }
        let subNs = UInt64(max(0, attoseconds) / 1_000_000_000)
        let total = secNs.partialValue.addingReportingOverflow(subNs)
        return total.overflow ? .max : total.partialValue
    }

    /// Local writes were enqueued — push pending batches now.
    func nudge() async {
        guard life.joined else { return }
        await pushPending()
    }

    /// Foreground hook (the registry twin of ChatRoomClient.kick):
    /// - `afterSuspension == false`: the process stayed live (short background
    ///   switch before keep-alive expiration, or network-path kick). Dead or
    ///   unjoined sessions redial now on fresh backoff; joined ones get a
    ///   non-disruptive deadline-checked probe.
    /// - `afterSuspension == true`: iOS genuinely suspended the process so any
    ///   open socket is almost certainly half-open/dead. Release any in-flight
    ///   batches, tear down the suspended socket immediately, and dial fresh
    ///   without waiting out `probeDeadlineNs`.
    func kick(afterSuspension: Bool = false) async {
        guard !life.closed else { return }
        life.resetBackoff()
        if afterSuspension {
            await delegate.resetPushable()
            guard !life.closed else { return }
            connect(afterSuspension: true)
            return
        }
        if life.socket == nil || !life.joined {
            connect()
            return
        }
        guard life.probeSentAt == nil, life.helloSentAt == nil else { return }  // already policed
        await life.sendProbe(owner: self)
    }

    /// Reconnect immediately after the store detects a sequence gap. A probe
    /// only proves liveness; it cannot repair rows that were missed.
    func redial() {
        guard !life.closed else { return }
        resetSessionState()
        life.scheduleReconnect(gen: life.generation, owner: self)
    }

    private func connect(afterSuspension: Bool = false) {
        guard let gen = life.beginDial(preserveConnectedGrace: afterSuspension, owner: self) else { return }
        resetSessionState()
        Task {
            guard let url = await urlProvider() else {
                // No URL = no token (refresh failed or signed out) — the most
                // confusing silent failure: everything cached renders, nothing
                // syncs. Say so and back off.
                roomLog.error("registry: no socket URL (token unavailable); backing off")
                await self.life.dialUnavailable(gen: gen, owner: self)
                return
            }
            await self.openSocket(url: url, gen: gen)
        }
    }

    private func openSocket(url: URL, gen: Int) async {
        guard life.open(URLRequest(url: url), gen: gen, owner: self) else { return }
        // Hello with the persisted cursor (nil asks for full state). The
        // deadline is armed BEFORE the send — an unanswered hello must never
        // hang the session.
        life.armHello()
        let cursor = await delegate.helloCursor()
        await send(HelloFrame(cursor: cursor, device: device))
    }

    // MARK: Timers

    private func presenceTick(gen: Int) async {
        guard gen == life.generation, life.joined else { return }
        let activity = await delegate.pendingActivity()
        if !presenceMode.isRelaxed {
            await sendPresenceBeat(activity: activity)
            return
        }
        // Relaxed `conn_presence` mode (W3-5):
        // - Keep active foreground chat viewport leases renewed on the 15s tick
        //   (< 45s Edge ACTIVITY_LEASE_MS) whenever a fresh foreground chat
        //   report is pending, and relay activity transitions promptly.
        // - Otherwise (idle, backgrounded, or off a chat), relax periodic
        //   safety beats to 120s (`relaxedPresenceIntervalNs`).
        let hasUnsentForegroundChat =
            activity.map {
                $0.foreground && $0.chatId != nil && $0.sequence != lastSentActivity?.sequence
            } ?? false
        let hasActivityTransition =
            activity.map {
                $0.sequence != lastSentActivity?.sequence && $0.isTransition(from: lastSentActivity)
            } ?? false
        if hasUnsentForegroundChat || hasActivityTransition {
            await sendPresenceBeat(activity: activity)
            return
        }
        let now = life.clock.now()
        let due = lastPresenceSentAt.map { now >= $0 && now - $0 >= Self.relaxedPresenceIntervalNs } ?? true
        if due {
            let carry = activity.flatMap { $0.sequence != lastSentActivity?.sequence ? $0 : nil }
            await sendPresenceBeat(activity: carry)
        }
    }

    private func sendPresenceBeat(activity: ActivityReport?) async {
        lastPresenceSentAt = life.clock.now()
        if let activity {
            lastSentActivity = activity
        }
        await send(PresenceFrame(at: nowMs(), activity: activity))
    }

    // MARK: Inbound

    private func handleInbound(_ message: URLSessionWebSocketTask.Message, gen: Int) async {
        guard gen == life.generation else { return }
        life.noteInbound()
        guard case .string(let text) = message else { return }
        if text == "pong" { return }  // transport lease refreshed; proves nothing
        let frame: ServerFrame
        do {
            frame = try JSONDecoder().decode(ServerFrame.self, from: Data(text.utf8))
        } catch {
            // Protocol breakdown — same as the Rust client: redial rather
            // than run blind against a server we can't parse.
            roomLog.error("registry: unparseable frame (\(String(describing: error), privacy: .public)); redialing")
            await failSession(gen: gen)
            return
        }
        life.noteProtocolFrame()

        switch frame {
        case .state(
            let seq, let full, let gcFloor, let rows, let presence, let trust, let clients, let notify,
            let connPresence, let legacyPeers):
            life.helloAnswered()
            let wasJoined = life.joined
            life.didJoin()
            serverSupportsNotify = notify
            let mode = RegistryPresenceMode(connPresence: connPresence, legacyPeers: legacyPeers)
            presenceMode = mode
            let rxNow = life.clock.now()
            if connPresence {
                peerPresence.removeAll()
            }
            for (peer, at) in presence {
                peerPresence[peer] = (at: at, receivedAt: rxNow)
            }
            await delegate.event(.presenceMode(mode))
            await delegate.event(
                .state(
                    seq: seq, full: full, gcFloor: gcFloor,
                    rows: rows, presence: presence))
            if !wasJoined {
                roomLog.info("registry: joined (seq=\(seq), full=\(full), rows=\(rows.count))")
                await delegate.event(.connected)
            }
            if let clients { await delegate.event(.clients(clients)) }
            if let trust { await delegate.event(.trust(length: trust.length, e2e: trust.e2e)) }
            // Anything pending (offline writes, reseeds) pushes now, and our
            // beat announces this device without waiting for the timer.
            await pushPending()
            let activity = await delegate.pendingActivity()
            let carry = activity.flatMap { $0.sequence != lastSentActivity?.sequence ? $0 : nil }
            await sendPresenceBeat(activity: carry)

        case .rows(let seq, let rows):
            await delegate.event(.rows(seq: seq, rows: rows))

        case .ack(let batch, let seq, let applied):
            await delegate.event(.ack(batch: batch, seq: seq, applied: applied))

        case .presence(let device, let at):
            peerPresence[device] = (at: at, receivedAt: life.clock.now())
            await delegate.event(.presence(device: device, at: at))

        case .presenceGone(let device, let at):
            peerPresence.removeValue(forKey: device)
            await delegate.event(.presenceGone(device: device, at: at))

        case .presenceMode(let legacyPeers):
            let prev = presenceMode
            let next = RegistryPresenceMode(connPresence: true, legacyPeers: legacyPeers)
            presenceMode = next
            await delegate.event(.presenceMode(next))
            // When `legacyPeers` flips false -> true while connected, beat
            // immediately so the newly joined legacy peer sees this device
            // online without waiting out the next 15s tick.
            if prev.isRelaxed && !next.isRelaxed {
                let activity = await delegate.pendingActivity()
                let carry = activity.flatMap { $0.sequence != lastSentActivity?.sequence ? $0 : nil }
                await sendPresenceBeat(activity: carry)
            }

        case .probeOk:
            break  // liveness proven; clocks already advanced above

        case .trust(let length, let e2e):
            await delegate.event(.trust(length: length, e2e: e2e))

        case .notified(let id, let status, let body):
            resolveNotify(id: id, status: status, body: body)

        case .error(let code, let message):
            // Rejections are server-attributed per device; surface loudly —
            // a silent reject looks exactly like a working app.
            roomLog.error("registry: server rejected a frame: \(code, privacy: .public): \(message, privacy: .public)")
        }
    }

    // MARK: Outbound

    private func pushPending() async {
        let batches = await delegate.takePushable()
        for batch in batches {
            await send(PushFrame(batch: batch.batch, ops: batch.ops))
        }
    }

    private func send(_ frame: some Encodable) async {
        guard let socket = life.socket, let data = try? JSONEncoder().encode(frame),
            let text = String(data: data, encoding: .utf8)
        else { return }
        try? await socket.send(.string(text))
    }
}

// MARK: - Wire frames (JSON text; mirror apps/edge/src/registry/registry-room.ts)

struct HelloFrame: Encodable {
    var t = "hello"
    var cursor: UInt64?
    var device: String
    /// `trust`: this client understands the `trust` frame. The room sends it
    /// only to sockets that declared the capability, because a client redials
    /// on a frame type it does not know; an older room ignores the field.
    /// `e2e1`: it reads and writes encrypted chats (docs/design/e2e-chats.md
    /// §8.2): the room answers with `state.clients` and key heads.
    /// `notify`: it understands the `notify` / `notified` request-reply pair
    /// for notification reports (N2, docs/design/do-cost.md).
    /// `conn_presence`: it derives peer liveness from live WebSockets +
    /// `presence_gone` / `presence_mode` (W3-5).
    var caps = RegistryCaps.hello

    // Explicit null for a nil cursor (synthesized Codable would omit the key;
    // the server treats both as "no cursor", but the wire doc says null).
    private enum CodingKeys: String, CodingKey { case t, cursor, device, caps }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(t, forKey: .t)
        try c.encode(cursor, forKey: .cursor)
        try c.encode(device, forKey: .device)
        try c.encode(caps, forKey: .caps)
    }
}

/// What this client declares in its hello (`registry::frames::CAPS`).
enum RegistryCaps {
    static let hello = ["trust", "e2e1", "notify", "conn_presence"]
}

struct NotifyFrame: Encodable {
    var t = "notify"
    var id: String
    var path: String
    var body: JSONValue
}

private struct PushFrame: Encodable {
    var t = "push"
    var batch: String
    var ops: [RegistryOp]
}

private struct PresenceFrame: Encodable {
    var t = "presence"
    var at: Int64
    /// Omitted entirely when there is nothing to refresh, so an ordinary beat
    /// stays the same frame it has always been.
    var activity: ActivityReport?
}

/// One activity report, used for both transports so the two cannot drift.
///
/// `chatId` is encoded explicitly as null rather than omitted: the synthesized
/// encoder would drop the key, and "no chat" must be stated, not implied.
struct ActivityReport: Encodable, Sendable, Equatable {
    var clientId: String
    var sequence: Int
    var platform = "ios"
    var foreground: Bool
    var interactionAgeMs: Int
    var chatId: String?

    enum CodingKeys: String, CodingKey {
        case clientId, sequence, platform, foreground, interactionAgeMs, chatId
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(clientId, forKey: .clientId)
        try c.encode(sequence, forKey: .sequence)
        try c.encode(platform, forKey: .platform)
        try c.encode(foreground, forKey: .foreground)
        try c.encode(interactionAgeMs, forKey: .interactionAgeMs)
        if let chatId { try c.encode(chatId, forKey: .chatId) } else { try c.encodeNil(forKey: .chatId) }
    }

    /// A transition — a different chat, or entering/leaving the foreground —
    /// as opposed to a refresh of a state already reported. Only a transition
    /// needs an HTTP request, because only it needs the reply.
    func isTransition(from previous: ActivityReport?) -> Bool {
        guard let previous else { return true }
        return previous.foreground != foreground || previous.chatId != chatId
    }
}

private struct ProbeFrame: Encodable {
    var t = "probe"
}

enum RegistryServerFrame: Decodable {
    case state(
        seq: UInt64, full: Bool, gcFloor: UInt64, rows: [RegistryRow], presence: [String: Int64], trust: TrustHead?,
        clients: [E2EReadinessInput.Client]?, notify: Bool, connPresence: Bool, legacyPeers: Bool)
    case rows(seq: UInt64, rows: [RegistryRow])
    case ack(batch: String, seq: UInt64, applied: UInt64)
    case presence(device: String, at: Int64)
    case presenceGone(device: String, at: Int64)
    case presenceMode(legacyPeers: Bool)
    case probeOk
    case error(code: String, message: String)
    case trust(length: UInt64, e2e: E2EHead?)
    case notified(id: String, status: Int, body: Data)

    private enum Keys: String, CodingKey {
        case t, seq, full, gcFloor, rows, presence, batch, applied, device, at, code, message, trust, length, e2e,
            clients, notify, connPresence, legacyPeers, id, status, body
    }

    struct TrustHead: Decodable {
        let length: UInt64
        let e2e: E2EHead?

        private enum Keys: String, CodingKey { case length, e2e }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Keys.self)
            length = try c.decode(UInt64.self, forKey: .length)
            e2e = (try? c.decodeIfPresent(E2EHead.self, forKey: .e2e)) ?? nil
        }
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .t) {
        case "state":
            let connPresence = (try? c.decodeIfPresent(Bool.self, forKey: .connPresence)) ?? false
            let legacyPeers =
                connPresence
                ? ((try? c.decodeIfPresent(Bool.self, forKey: .legacyPeers)) ?? true)
                : true
            self = .state(
                seq: try c.decode(UInt64.self, forKey: .seq),
                full: try c.decode(Bool.self, forKey: .full),
                gcFloor: try c.decodeIfPresent(UInt64.self, forKey: .gcFloor) ?? 0,
                rows: try c.decode([RegistryRow].self, forKey: .rows),
                presence: try c.decodeIfPresent([String: Int64].self, forKey: .presence) ?? [:],
                trust: try c.decodeIfPresent(TrustHead.self, forKey: .trust),
                // A malformed list costs the readiness lines, never the join.
                clients: (try? c.decodeIfPresent([E2EReadinessInput.Client].self, forKey: .clients)) ?? nil,
                notify: (try? c.decodeIfPresent(Bool.self, forKey: .notify)) ?? false,
                connPresence: connPresence,
                legacyPeers: legacyPeers)
        case "trust":
            self = .trust(
                length: try c.decode(UInt64.self, forKey: .length),
                e2e: (try? c.decodeIfPresent(E2EHead.self, forKey: .e2e)) ?? nil)
        case "rows":
            self = .rows(
                seq: try c.decode(UInt64.self, forKey: .seq),
                rows: try c.decode([RegistryRow].self, forKey: .rows))
        case "ack":
            self = .ack(
                batch: try c.decode(String.self, forKey: .batch),
                seq: try c.decode(UInt64.self, forKey: .seq),
                applied: try c.decodeIfPresent(UInt64.self, forKey: .applied) ?? 0)
        case "presence":
            self = .presence(
                device: try c.decode(String.self, forKey: .device),
                at: try c.decode(Int64.self, forKey: .at))
        case "presence_gone":
            let at: Int64
            if let intAt = try? c.decode(Int64.self, forKey: .at) {
                at = intAt
            } else {
                at = Int64(try c.decode(Double.self, forKey: .at))
            }
            self = .presenceGone(
                device: try c.decode(String.self, forKey: .device),
                at: at)
        case "presence_mode":
            self = .presenceMode(
                legacyPeers: try c.decode(Bool.self, forKey: .legacyPeers))
        case "probe-ok":  // the tag has a hyphen — bit the Rust side too
            self = .probeOk
        case "notified":
            let id = try c.decode(String.self, forKey: .id)
            let status = try c.decode(Int.self, forKey: .status)
            let bodyValue = try c.decodeIfPresent(JSONValue.self, forKey: .body) ?? .object([:])
            let bodyData = try JSONEncoder().encode(bodyValue)
            self = .notified(id: id, status: status, body: bodyData)
        case "error":
            self = .error(
                code: try c.decodeIfPresent(String.self, forKey: .code) ?? "unknown",
                message: try c.decodeIfPresent(String.self, forKey: .message) ?? "")
        case let tag:
            throw DecodingError.dataCorrupted(
                .init(
                    codingPath: [Keys.t],
                    debugDescription: "unknown frame: \(tag)"))
        }
    }
}

private typealias ServerFrame = RegistryServerFrame
