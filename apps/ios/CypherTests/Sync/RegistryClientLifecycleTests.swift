// RegistryClient socket lifecycle against a fake transport and manual clock:
// hello and probe deadlines, backoff, the generation guard and kick().

import Observation
import XCTest
@testable import Cypher

@MainActor
final class RegistryClientLifecycleTests: XCTestCase {
    private let clock = ManualRoomClock()
    private let transport = FakeWebSocketTransport()
    private let log = EventLog()
    private var client: RegistryClient!

    private static let state = #"{"t":"state","seq":1,"full":true,"rows":[]}"#
    private static let ms: UInt64 = 1_000_000

    override func setUp() async throws {
        let log = log
        client = RegistryClient(
            device: "phone",
            urlProvider: { URL(string: "wss://edge.test/registry/org/ws") },
            rowsRequest: { _ in nil },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { nil }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in }, event: { log.append($0) }),
            transport: transport, clock: clock)
    }

    override func tearDown() async throws {
        await client.stop()
    }

    private func open(file: StaticString = #filePath, line: UInt = #line) async throws -> FakeWebSocket {
        await client.start()
        try await waitUntil("initial hello never sent", file: file, line: line) {
            transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        return try transport.socket(at: 0, file: file, line: line)
    }

    private func join(_ socket: FakeWebSocket) async {
        let joins = log.count("connected")
        socket.deliver(.string(Self.state))
        await eventually { log.count("connected") == joins + 1 }
    }

    private func advance(seconds: Int) async {
        for _ in 0..<seconds {
            await tick(clock)
        }
    }

    /// Steps time a second at a time until `condition` holds.
    private func advance(upTo seconds: Int, until condition: () -> Bool) async {
        for _ in 0..<seconds where !condition() {
            await tick(clock, unless: condition)
        }
        // The last step's tick may still be tearing the session down.
        await eventually("still waiting after \(seconds)s") { condition() }
    }

    /// Moves time past a reconnect delay once its timer is armed.
    @discardableResult
    private func expectRedial(
        after delayMs: UInt64, sockets expected: Int,
        file: StaticString = #filePath, line: UInt = #line
    ) async throws -> FakeWebSocket {
        try await waitUntil("backoff timer of \(delayMs)ms never armed", file: file, line: line) {
            clock.hasSleeper(lasting: delayMs * Self.ms, for: .reconnect)
        }
        clock.advance(nanoseconds: (delayMs - 1) * Self.ms)
        await settle()
        XCTAssertEqual(
            transport.sockets.count, expected - 1, "redialed before \(delayMs)ms", file: file, line: line)
        clock.advance(nanoseconds: Self.ms)
        try await waitUntil("no redial after \(delayMs)ms", file: file, line: line) {
            transport.sockets.count == expected
        }
        return try transport.socket(at: expected - 1, file: file, line: line)
    }

    private func probes(_ socket: FakeWebSocket) -> Int {
        socket.sentStrings.filter { $0.contains(#""t":"probe""#) }.count
    }

    func testUnansweredHelloRedialsAfterItsDeadline() async throws {
        let socket = try await open()
        await advance(seconds: 14)
        XCTAssertNil(socket.closeCode)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
        XCTAssertGreaterThanOrEqual(log.count("disconnected"), 1)
        try await expectRedial(after: 250, sockets: 2)
    }

    func testUnansweredProbeRedialsAfterItsDeadline() async throws {
        let socket = try await open()
        await join(socket)
        await client.kick()
        XCTAssertEqual(probes(socket), 1)
        await advance(seconds: 9)
        XCTAssertNil(socket.closeCode)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
    }

    func testAnsweredProbeKeepsTheSession() async throws {
        let socket = try await open()
        await join(socket)
        await client.kick()
        socket.deliver(.string(#"{"t":"probe-ok"}"#))
        await settle()
        await advance(seconds: 12)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)
    }

    func testBackoffDoublesPerFailureAndResetsOnlyAfterHealthySession() async throws {
        let first = try await open()
        first.fail()
        let second = try await expectRedial(after: 250, sockets: 2)
        second.fail()
        let third = try await expectRedial(after: 500, sockets: 3)
        await eventually { third.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        await join(third)
        // Dropped before 30s healthy-session threshold: backoff keeps doubling (1000ms).
        clock.advance(nanoseconds: 10_000_000_000)
        // Confirm the 1 s liveness tick re-armed so expectRedial(after: 1000)
        // must distinguish the 1000 ms reconnect backoff from it.
        await eventually("liveness tick never re-armed") {
            clock.hasSleeper(lasting: livenessTickNs, for: .liveness)
        }
        third.fail()
        let fourth = try await expectRedial(after: 1000, sockets: 4)
        await eventually { fourth.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        await join(fourth)
        // Stayed connected for >= 30s: healthy session resets backoff to 250ms.
        clock.advance(nanoseconds: 30_000_000_000)
        fourth.fail()
        try await expectRedial(after: 250, sockets: 5)
    }

    func testKickRedialsAnUnjoinedSessionImmediately() async throws {
        _ = try await open()
        await client.kick()
        await eventually { transport.sockets.count == 2 }
    }

    func testFramesFromASupersededSocketAreIgnored() async throws {
        let first = try await open()
        await client.kick()
        try await waitUntil("kick never dialed second socket") { transport.sockets.count == 2 }
        let second = try transport.socket(at: 1)
        first.deliver(.string(Self.state))
        await settle()
        XCTAssertEqual(log.count("connected"), 0, "a stale socket's state must not join")
        XCTAssertNil(second.closeCode)
        XCTAssertEqual(transport.sockets.count, 2)
    }

    func testKickProbesAJoinedSessionOnce() async throws {
        let socket = try await open()
        await join(socket)
        await client.kick()
        await client.kick()
        await settle()
        XCTAssertEqual(probes(socket), 1, "an outstanding probe is already policed")
        XCTAssertEqual(transport.sockets.count, 1)
    }

    func testKickRestartsBackoff() async throws {
        let first = try await open()
        first.fail()
        let second = try await expectRedial(after: 250, sockets: 2)
        second.fail()
        await eventually { clock.hasSleeper(lasting: 500 * Self.ms, for: .reconnect) }
        await client.kick()
        try await waitUntil("kick never dialed third socket") { transport.sockets.count == 3 }
        try transport.socket(at: 2).fail()
        try await expectRedial(after: 250, sockets: 4)
    }

    func testDeadlineTeardownRedialsOnce() async throws {
        let socket = try await open()
        await advance(seconds: 14)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
        try await expectRedial(after: 250, sockets: 2)
        clock.advance(nanoseconds: 1_000 * Self.ms)
        await settle()
        XCTAssertEqual(transport.sockets.count, 2, "the torn-down socket's own error must not redial again")
        XCTAssertEqual(log.count("disconnected"), 1)
    }

    func testKickDuringBackoffDialsOnce() async throws {
        let first = try await open()
        first.fail()
        await eventually { clock.hasSleeper(lasting: 250 * Self.ms, for: .reconnect) }
        await client.kick()
        try await waitUntil("kick never dialed second socket") { transport.sockets.count == 2 }
        clock.advance(nanoseconds: 300 * Self.ms)
        await settle()
        XCTAssertEqual(transport.sockets.count, 2, "the superseded backoff timer must not dial again")
        XCTAssertNil(try transport.socket(at: 1).closeCode)
    }

    func testRedialClosesTheSupersededSocket() async throws {
        let first = try await open()
        await client.kick()
        try await waitUntil("kick never dialed second socket") { transport.sockets.count == 2 }
        XCTAssertNotNil(first.closeCode, "a replaced socket must be closed, not leaked")
        await settle()
        XCTAssertEqual(log.count("disconnected"), 0)
        XCTAssertNil(try transport.socket(at: 1).closeCode)
    }

    // MARK: Chain-head pushes (T1, docs/design/do-cost.md)

    func testHelloDeclaresTheTrustE2e1NotifyAndConnPresenceCapabilities() async throws {
        let socket = try await open()
        let hello = socket.sentStrings.first { $0.contains(#""t":"hello""#) } ?? ""
        XCTAssertTrue(
            hello.contains(#""caps":["trust","e2e1","notify","conn_presence","paged_sync"]"#), hello)
    }

    func testStateTrustAndTrustFramesBecomeTrustEvents() async throws {
        let socket = try await open()
        socket.deliver(.string(#"{"t":"state","seq":1,"full":true,"rows":[],"trust":{"length":3}}"#))
        await eventually { log.events.contains("trust(length: 3, e2e: nil)") }
        let connected = log.events.firstIndex(of: "connected")
        let head = log.events.firstIndex(of: "trust(length: 3, e2e: nil)")
        XCTAssertNotNil(connected)
        XCTAssertLessThan(connected ?? .max, head ?? .min, "joined before the head")
        socket.deliver(.string(#"{"t":"trust","length":4}"#))
        await eventually { log.events.contains("trust(length: 4, e2e: nil)") }
        XCTAssertNil(socket.closeCode, "a known frame keeps the session")
    }

    func testAStateWithoutTrustReportsNoHead() async throws {
        // An older Worker: no `state.trust`, so DeviceTrustStore keeps polling.
        let socket = try await open()
        await join(socket)
        await settle()
        XCTAssertFalse(log.events.contains { $0.hasPrefix("trust") }, "\(log.events)")
    }

    // MARK: Hedged first poll (C1, docs/design/do-cost.md)

    /// A client whose rows pulls are counted; `cursor` nil is a registry that
    /// never synced.
    private func countingClient(cursor: UInt64?) -> (RegistryClient, PullCount) {
        let pulls = PullCount()
        let log = log
        let client = RegistryClient(
            device: "phone",
            urlProvider: { URL(string: "wss://edge.test/registry/org/ws") },
            rowsRequest: { _ in
                pulls.add()
                return nil
            },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { cursor }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in }, event: { log.append($0) }),
            transport: transport, clock: clock)
        return (client, pulls)
    }

    private static let firstPollNs = RoomSocketLifecycle<RegistryClient>.Timing().firstPollNs

    func testAWarmStartPollsOnlyOnceTheHedgeHasPassed() async {
        let (warm, pulls) = countingClient(cursor: 7)
        await warm.start()
        await eventually { transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true }
        await eventually("first poll never armed") { clock.hasSleeper(lasting: Self.firstPollNs, for: .poll) }
        await settle()
        XCTAssertEqual(pulls.value, 0, "no pull beside the dial")
        clock.advance(nanoseconds: Self.firstPollNs)
        await eventually("an unanswered hello gets its pull at 1.5 s") { pulls.value == 1 }
        await warm.stop()
    }

    func testAJoinInsideTheHedgeNeverPolls() async throws {
        let (warm, pulls) = countingClient(cursor: 7)
        await warm.start()
        try await waitUntil("initial hello never sent") {
            transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        await join(try transport.socket(at: 0))
        await eventually("first poll never armed") { clock.hasSleeper(lasting: Self.firstPollNs, for: .poll) }
        clock.advance(nanoseconds: Self.firstPollNs)
        await settle()
        XCTAssertEqual(pulls.value, 0)
        await warm.stop()
    }

    func testAColdStartPollsAtOnce() async {
        let (cold, pulls) = countingClient(cursor: nil)
        await cold.start()
        await eventually("a registry that never synced pulls beside its dial") { pulls.value == 1 }
        await cold.stop()
    }

    // MARK: Post-suspension immediate redial & reconnect grace

    func testKickAfterSuspensionImmediatelyRedialsJoinedSessionAndResetsPushable() async throws {
        let resetCount = PullCount()
        let localLog = EventLog()
        let localTransport = FakeWebSocketTransport()
        let localClock = ManualRoomClock()
        let localClient = RegistryClient(
            device: "phone",
            urlProvider: { URL(string: "wss://edge.test/registry/org/ws") },
            rowsRequest: { _ in nil },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { nil }, takePushable: { [] },
                resetPushable: { resetCount.add() },
                acknowledge: { _, _ in }, event: { localLog.append($0) }),
            transport: localTransport, clock: localClock)

        await localClient.start()
        try await waitUntil("local initial hello never sent") {
            localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        let first = try localTransport.socket(at: 0)
        first.deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 1 }

        await localClient.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick did not redial immediately") { localTransport.sockets.count == 2 }
        XCTAssertEqual(resetCount.value, 1, "in-flight batches must become pushable again before redial")
        XCTAssertEqual(first.closeCode, .goingAway)
        XCTAssertEqual(probes(first), 0, "suspended socket must be torn down directly, not probed")

        let second = try localTransport.socket(at: 1)
        await eventually { second.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        second.deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 2 }
        XCTAssertEqual(localLog.count("disconnected"), 0, "fast post-suspension redial must not flash disconnected")
        await localClient.stop()
    }

    func testKickAfterSuspensionSurfacesDisconnectedWhenGraceWindowExpires() async throws {
        let graceNs = RoomSocketLifecycle<RegistryClient>.Timing().reconnectGraceNs
        let first = try await open()
        await join(first)

        await client.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick never dialed second socket") { transport.sockets.count == 2 }
        await eventually("reconnect grace timer never armed") {
            clock.hasSleeper(lasting: graceNs, for: .reconnectGrace)
        }

        clock.advance(nanoseconds: graceNs - 1)
        await settle()
        XCTAssertEqual(log.count("disconnected"), 0)

        clock.advance(nanoseconds: 1)
        await eventually("grace expiry must surface disconnected") { log.count("disconnected") == 1 }
    }

    func testKickAfterSuspensionSurfacesDisconnectedImmediatelyWhenFreshDialFails() async throws {
        let first = try await open()
        await join(first)

        await client.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick never dialed second socket") { transport.sockets.count == 2 }
        let second = try transport.socket(at: 1)
        await eventually { second.sentStrings.contains { $0.contains(#""t":"hello""#) } }

        // Immediate socket failure reports disconnected right away (no grace delay).
        second.fail()
        await eventually { log.count("disconnected") == 1 }
    }

    func testKickAfterSuspensionSurfacesDisconnectedImmediatelyWhenTokenUnavailable() async throws {
        final class URLToggle: @unchecked Sendable {
            private let lock = NSLock()
            private var allow = true
            var enabled: Bool {
                get { lock.withLock { allow } }
                set { lock.withLock { allow = newValue } }
            }
        }
        let toggle = URLToggle()
        let localLog = EventLog()
        let localTransport = FakeWebSocketTransport()
        let localClock = ManualRoomClock()
        let localClient = RegistryClient(
            device: "phone",
            urlProvider: {
                toggle.enabled ? URL(string: "wss://edge.test/registry/org/ws") : nil
            },
            rowsRequest: { _ in nil },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { nil }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in }, event: { localLog.append($0) }),
            transport: localTransport, clock: localClock)

        await localClient.start()
        try await waitUntil("local initial hello never sent") {
            localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        try localTransport.socket(at: 0).deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 1 }

        toggle.enabled = false
        await localClient.kick(afterSuspension: true)
        await eventually("missing URL during post-suspension redial must report disconnected") {
            localLog.count("disconnected") == 1
        }
        await localClient.stop()
    }

    func testKickWithoutSuspensionPreservesJoinedSocket() async throws {
        let socket = try await open()
        await join(socket)

        await client.kick(afterSuspension: false)
        await settle()
        XCTAssertEqual(probes(socket), 1)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)
    }

    // MARK: Notification reports over registry WebSocket (N2, docs/design/do-cost.md)

    func testNotifyAndNotifiedWireFrameCodecRoundTrip() throws {
        let helloData = try JSONEncoder().encode(HelloFrame(cursor: nil, device: "phone"))
        let hello = try XCTUnwrap(JSONSerialization.jsonObject(with: helloData) as? [String: Any])
        XCTAssertEqual(
            hello["caps"] as? [String], ["trust", "e2e1", "notify", "conn_presence", "paged_sync"])

        let report = ActivityReport(
            clientId: "install-1", sequence: 42, foreground: true, interactionAgeMs: 0, chatId: nil)
        let reportData = try JSONEncoder().encode(report)
        let parsedBody = try JSONDecoder().decode(JSONValue.self, from: reportData)
        let notifyData = try JSONEncoder().encode(NotifyFrame(id: "req-1", path: "activity", body: parsedBody))
        let notifyObj = try XCTUnwrap(JSONSerialization.jsonObject(with: notifyData) as? [String: Any])
        XCTAssertEqual(notifyObj["t"] as? String, "notify")
        XCTAssertEqual(notifyObj["id"] as? String, "req-1")
        XCTAssertEqual(notifyObj["path"] as? String, "activity")
        let bodyObj = try XCTUnwrap(notifyObj["body"] as? [String: Any])
        XCTAssertEqual(bodyObj["clientId"] as? String, "install-1")
        XCTAssertEqual(bodyObj["sequence"] as? Int, 42)
        XCTAssertEqual(bodyObj["foreground"] as? Bool, true)
        XCTAssertTrue(bodyObj["chatId"] is NSNull)

        let stateWithNotify = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(
                #"{"t":"state","seq":1,"full":true,"rows":[],"notify":true,"connPresence":true,"legacyPeers":false}"#
                    .utf8))
        if case .state(_, _, _, _, _, _, _, let notify, let connPresence, let legacyPeers) = stateWithNotify {
            XCTAssertTrue(notify)
            XCTAssertTrue(connPresence)
            XCTAssertFalse(legacyPeers)
        } else {
            XCTFail("expected state frame")
        }

        let stateLegacy = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"state","seq":1,"full":true,"rows":[]}"#.utf8))
        if case .state(_, _, _, _, _, _, _, let notify, let connPresence, let legacyPeers) = stateLegacy {
            XCTAssertFalse(notify)
            XCTAssertFalse(connPresence)
            XCTAssertTrue(legacyPeers)
        } else {
            XCTFail("expected state frame")
        }

        let notified = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(
                #"{"t":"notified","id":"req-1","status":200,"body":{"ok":true,"available":true,"scope":"aaaa","readEventIds":["e1"],"badgeCount":2,"badgeRevision":9}}"#
                    .utf8))
        if case .notified(let id, let status, let rawBody) = notified {
            XCTAssertEqual(id, "req-1")
            XCTAssertEqual(status, 200)
            let decoded = try XCTUnwrap(JSONSerialization.jsonObject(with: rawBody) as? [String: Any])
            XCTAssertEqual(decoded["ok"] as? Bool, true)
            XCTAssertEqual(decoded["scope"] as? String, "aaaa")
            XCTAssertEqual(decoded["readEventIds"] as? [String], ["e1"])
            XCTAssertEqual(decoded["badgeCount"] as? Int, 2)
            XCTAssertEqual(decoded["badgeRevision"] as? Int, 9)
        } else {
            XCTFail("expected notified frame")
        }
    }

    func testNotifyResolvesOnMatchingNotifiedReply() async throws {
        let socket = try await open()
        socket.deliver(.string(#"{"t":"state","seq":1,"full":true,"rows":[],"notify":true}"#))
        await eventually { log.count("connected") == 1 }

        let payload = try JSONEncoder().encode(
            ActivityReport(clientId: "c1", sequence: 7, foreground: true, interactionAgeMs: 0, chatId: "chat-1"))
        let client = client!
        let call = Task { try await client.notify(path: "activity", body: payload) }

        await eventually("notify frame sent") {
            socket.sentStrings.contains { $0.contains(#""t":"notify""#) }
        }
        let sentText = try XCTUnwrap(socket.sentStrings.first { $0.contains(#""t":"notify""#) })
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(sentText.utf8)) as? [String: Any])
        let id = try XCTUnwrap(sent["id"] as? String)
        XCTAssertEqual(sent["path"] as? String, "activity")
        XCTAssertEqual((sent["body"] as? [String: Any])?["chatId"] as? String, "chat-1")

        let replyJSON =
            #"{"t":"notified","id":"\#(id)","status":200,"body":{"ok":true,"available":true,"scope":"s1","readEventIds":[],"badgeCount":3,"badgeRevision":5}}"#
        socket.deliver(.string(replyJSON))

        let (status, body) = try await call.value
        XCTAssertEqual(status, 200)
        let decoded = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any])
        XCTAssertEqual(decoded["scope"] as? String, "s1")
        XCTAssertEqual(decoded["badgeCount"] as? Int, 3)
        XCTAssertEqual(decoded["badgeRevision"] as? Int, 5)
    }

    func testNotifyFailsImmediatelyWhenNotJoinedOrLegacyWorker() async throws {
        let payload = Data(#"{"clientId":"c1","sequence":1}"#.utf8)
        do {
            _ = try await client.notify(path: "activity", body: payload)
            XCTFail("expected unavailable while disconnected")
        } catch let error as RegistryNotifyError {
            XCTAssertEqual(error, .unavailable)
        }

        // Legacy Worker: state omits `notify: true`.
        let socket = try await open()
        await join(socket)
        do {
            _ = try await client.notify(path: "activity", body: payload)
            XCTFail("expected unavailable when server omitted notify")
        } catch let error as RegistryNotifyError {
            XCTAssertEqual(error, .unavailable)
        }
        XCTAssertFalse(socket.sentStrings.contains { $0.contains(#""t":"notify""#) })
    }

    func testNotifyFailsInFlightWhenSocketDropsAndOnTimeout() async throws {
        let socket = try await open()
        socket.deliver(.string(#"{"t":"state","seq":1,"full":true,"rows":[],"notify":true}"#))
        await eventually { log.count("connected") == 1 }

        let payload = Data(#"{"clientId":"c1","sequence":2}"#.utf8)
        let client = client!
        let inflight = Task { try await client.notify(path: "activity", body: payload, timeout: .seconds(5)) }
        await eventually("notify frame sent") {
            socket.sentStrings.contains { $0.contains(#""t":"notify""#) }
        }
        socket.fail()
        do {
            _ = try await inflight.value
            XCTFail("expected disconnected error on socket drop")
        } catch let error as RegistryNotifyError {
            XCTAssertEqual(error, .disconnected)
        }

        // Reconnect and verify deterministic timeout via ManualRoomClock.
        let second = try await expectRedial(after: 250, sockets: 2)
        await eventually { second.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        second.deliver(.string(#"{"t":"state","seq":1,"full":true,"rows":[],"notify":true}"#))
        await eventually { log.count("connected") == 2 }

        let timedOut = Task { try await client.notify(path: "activity", body: payload, timeout: .seconds(5)) }
        await eventually("timeout sleeper armed") { clock.hasSleeper(lasting: 5_000_000_000, for: .notifyTimeout) }
        clock.advance(nanoseconds: 5_000_000_000)
        do {
            _ = try await timedOut.value
            XCTFail("expected timedOut error")
        } catch let error as RegistryNotifyError {
            XCTAssertEqual(error, .timedOut)
        }
    }

    // MARK: Connection-lifecycle presence (W3-5, conn_presence)

    private func presenceBeats(_ socket: FakeWebSocket) -> [[String: Any]] {
        socket.sentStrings.compactMap { text -> [String: Any]? in
            guard let obj = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
                obj["t"] as? String == "presence"
            else { return nil }
            return obj
        }
    }

    private func advancePresenceTick(_ clock: ManualRoomClock) async {
        await eventually("presence timer never re-armed") {
            clock.hasSleeper(lasting: RegistryClient.presenceIntervalNs, for: .extra(0))
        }
        clock.advance(nanoseconds: RegistryClient.presenceIntervalNs)
        await settle()
    }

    func testConnPresenceFrameDecodingSupportsIntAndDoubleTimestamps() throws {
        let goneInt = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"presence_gone","device":"mac-a","at":1735689600123}"#.utf8))
        if case .presenceGone(let device, let at) = goneInt {
            XCTAssertEqual(device, "mac-a")
            XCTAssertEqual(at, 1_735_689_600_123)
        } else {
            XCTFail("expected presenceGone frame")
        }

        let goneDouble = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"presence_gone","device":"mac-b","at":1735689600123.5}"#.utf8))
        if case .presenceGone(let device, let at) = goneDouble {
            XCTAssertEqual(device, "mac-b")
            XCTAssertEqual(at, 1_735_689_600_123)
        } else {
            XCTFail("expected presenceGone frame")
        }

        let mode = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"presence_mode","legacyPeers":true}"#.utf8))
        if case .presenceMode(let legacyPeers) = mode {
            XCTAssertTrue(legacyPeers)
        } else {
            XCTFail("expected presenceMode frame")
        }
    }

    func testConnPresenceGoneAndModeUpdateClientWithoutRedial() async throws {
        let socket = try await open()
        socket.deliver(
            .string(
                #"{"t":"state","seq":1,"full":true,"rows":[],"presence":{"mac":1000},"connPresence":true,"legacyPeers":false}"#
            ))
        await eventually { log.count("connected") == 1 }
        await eventually("initial presence beat never sent") { !self.presenceBeats(socket).isEmpty }

        let initialMode = await client.presenceMode
        XCTAssertEqual(initialMode, RegistryPresenceMode(connPresence: true, legacyPeers: false))
        XCTAssertTrue(initialMode.isRelaxed)
        let macOnline = await client.isPeerOnline("mac")
        XCTAssertTrue(macOnline)
        let liveBefore = await client.livePresence
        XCTAssertEqual(liveBefore["mac"], 1000)

        // Authoritative presence_gone marks peer offline immediately without redialing.
        socket.deliver(.string(#"{"t":"presence_gone","device":"mac","at":2000}"#))
        await eventually { log.events.contains(#"presenceGone(device: "mac", at: 2000)"#) }
        let macAfterGone = await client.isPeerOnline("mac")
        XCTAssertFalse(macAfterGone)
        let liveAfterGone = await client.livePresence
        XCTAssertNil(liveAfterGone["mac"])
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)

        // presence_mode flipping legacyPeers false -> true updates mode and beats immediately.
        let beatsBeforeFlip = presenceBeats(socket).count
        socket.deliver(.string(#"{"t":"presence_mode","legacyPeers":true}"#))
        await eventually("immediate beat on legacyPeers=true") {
            self.presenceBeats(socket).count == beatsBeforeFlip + 1
        }
        let legacyMode = await client.presenceMode
        XCTAssertEqual(legacyMode, RegistryPresenceMode(connPresence: true, legacyPeers: true))
        XCTAssertFalse(legacyMode.isRelaxed)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)

        // Flipping back to legacyPeers: false relaxes mode without redial or extra beat.
        let beatsBeforeRelax = presenceBeats(socket).count
        socket.deliver(.string(#"{"t":"presence_mode","legacyPeers":false}"#))
        await eventually {
            await self.client.presenceMode == RegistryPresenceMode(connPresence: true, legacyPeers: false)
        }
        await settle()
        XCTAssertEqual(presenceBeats(socket).count, beatsBeforeRelax)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)
    }

    func testConnPresenceRelaxesPeriodicBeatsAndPreservesForegroundChatActivityLease() async throws {
        var activity: ActivityReport?
        let localLog = EventLog()
        let localTransport = FakeWebSocketTransport()
        let localClock = ManualRoomClock()
        let localClient = RegistryClient(
            device: "phone",
            urlProvider: { URL(string: "wss://edge.test/registry/org/ws") },
            rowsRequest: { _ in nil },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { nil }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in }, event: { localLog.append($0) },
                pendingActivity: { activity }),
            transport: localTransport, clock: localClock)

        await localClient.start()
        try await waitUntil("initial hello never sent") {
            localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        let socket = try localTransport.socket(at: 0)
        socket.deliver(
            .string(#"{"t":"state","seq":1,"full":true,"rows":[],"connPresence":true,"legacyPeers":false}"#))
        await eventually { localLog.count("connected") == 1 }
        await eventually("connect presence beat never sent") { self.presenceBeats(socket).count == 1 }

        // Idle in relaxed mode: 7 ticks (105s) send zero periodic beats; 8th tick (120s) sends 1 safety beat.
        for _ in 0..<7 {
            await advancePresenceTick(localClock)
            socket.deliver(.string("pong"))
        }
        XCTAssertEqual(presenceBeats(socket).count, 1, "no 15s beats while idle in relaxed conn_presence mode")

        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await eventually("120s safety beat never sent") { self.presenceBeats(socket).count == 2 }

        // Active foreground chat: fresh sequence on each 15s tick renews Edge's 45s activity lease.
        activity = ActivityReport(
            clientId: "inst-1", sequence: 10, foreground: true, interactionAgeMs: 0, chatId: "chat-1")
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await eventually("foreground chat activity beat never sent") { self.presenceBeats(socket).count == 3 }
        let fgBeat1 = try XCTUnwrap(presenceBeats(socket).last?["activity"] as? [String: Any])
        XCTAssertEqual(fgBeat1["chatId"] as? String, "chat-1")
        XCTAssertEqual(fgBeat1["sequence"] as? Int, 10)

        activity = ActivityReport(
            clientId: "inst-1", sequence: 11, foreground: true, interactionAgeMs: 0, chatId: "chat-1")
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await eventually("second foreground chat refresh never sent") { self.presenceBeats(socket).count == 4 }

        // Activity transition to background goes out promptly, then relaxes back to 120s.
        activity = ActivityReport(
            clientId: "inst-1", sequence: 12, foreground: false, interactionAgeMs: 0, chatId: nil)
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await eventually("background transition beat never sent") { self.presenceBeats(socket).count == 5 }

        // Unchanged background report does not beat at 15s/30s.
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        XCTAssertEqual(presenceBeats(socket).count, 5, "backgrounded steady state stays quiet between 120s beats")

        // Flipping legacyPeers -> true beats immediately and resumes 15s cadence.
        socket.deliver(.string(#"{"t":"presence_mode","legacyPeers":true}"#))
        await eventually("immediate beat on legacyPeers flip") { self.presenceBeats(socket).count == 6 }
        await advancePresenceTick(localClock)
        socket.deliver(.string("pong"))
        await eventually("legacy 15s cadence resumed") { self.presenceBeats(socket).count == 7 }

        await localClient.stop()
    }

    func testOlderEdgeWithoutConnPresenceKeeps15sBeatsAnd45sTtl() async throws {
        let socket = try await open()
        socket.deliver(.string(#"{"t":"state","seq":1,"full":true,"rows":[],"presence":{"mac":500}}"#))
        await eventually { log.count("connected") == 1 }
        await eventually("initial beat") { self.presenceBeats(socket).count == 1 }

        let mode = await client.presenceMode
        XCTAssertEqual(mode, RegistryPresenceMode(connPresence: false, legacyPeers: true))
        XCTAssertFalse(mode.isRelaxed)

        // Legacy mode beats on every 15s tick.
        await advancePresenceTick(clock)
        socket.deliver(.string("pong"))
        await eventually("15s beat on older Edge") { self.presenceBeats(socket).count == 2 }
        let onlineAt15s = await client.isPeerOnline("mac")
        XCTAssertTrue(onlineAt15s)

        await advancePresenceTick(clock)
        socket.deliver(.string("pong"))
        await eventually("30s beat on older Edge") { self.presenceBeats(socket).count == 3 }
        let onlineAt30s = await client.isPeerOnline("mac")
        XCTAssertTrue(onlineAt30s)

        // 45s without a fresh beat from mac expires mac on legacy Edge.
        await advancePresenceTick(clock)
        socket.deliver(.string("pong"))
        await eventually("45s beat on older Edge") { self.presenceBeats(socket).count == 4 }
        let onlineAt45s = await client.isPeerOnline("mac")
        XCTAssertFalse(onlineAt45s)
    }

    func testWorkspaceStoreConnPresenceTtlSwitchingPresenceGoneAndLegacyFallback() {
        var now: Int64 = 1_000_000
        let config = AppConfig(
            edgeURL: URL(string: "http://localhost:1")!, mode: .dev, userId: "u", orgId: "o",
            deviceId: "phone", deviceName: "Phone", devBearer: "dev")
        let store = WorkspaceStore(config: config)
        store.clockMs = { now }

        // Default / older Edge: exact 45s fallback TTL.
        XCTAssertEqual(store.activePresenceTtlMs, 45_000)
        store.handle(.state(seq: 1, full: true, gcFloor: 0, rows: [], presence: ["mac": now]))
        store.handle(.connected)
        now += 44_999
        XCTAssertTrue(store.deviceOnline("mac"), "online right before 45s legacy TTL")
        now += 1
        XCTAssertFalse(store.deviceOnline("mac"), "offline at 45s legacy TTL")

        // Wave 3 conn_presence relaxed mode: 180s safety TTL.
        store.handle(.presenceMode(RegistryPresenceMode(connPresence: true, legacyPeers: false)))
        XCTAssertEqual(store.activePresenceTtlMs, 180_000)
        store.handle(.state(seq: 2, full: false, gcFloor: 0, rows: [], presence: ["mac": now, "linux": now]))
        now += 60_000
        XCTAssertTrue(store.deviceOnline("mac"), "stays online past 45s under relaxed conn_presence")
        XCTAssertTrue(store.deviceOnline("linux"))
        now += 119_999
        XCTAssertTrue(store.deviceOnline("mac"), "still online at 179.999s under 180s safety TTL")
        now += 1
        XCTAssertFalse(store.deviceOnline("mac"), "expires at 180s safety TTL ceiling")

        // Immediate offline on presence_gone even right after a fresh beat.
        store.handle(.presence(device: "mac", at: now))
        XCTAssertTrue(store.deviceOnline("mac"))
        now += 10
        store.handle(.presenceGone(device: "mac", at: now))
        XCTAssertFalse(store.deviceOnline("mac"), "presence_gone marks peer offline immediately")
        XCTAssertNil(store.presence["mac"])

        // Authoritative state replace in conn_presence drops peers absent from fresh snapshot.
        store.handle(.presence(device: "mac", at: now))
        store.handle(.presence(device: "linux", at: now))
        XCTAssertTrue(store.deviceOnline("mac"))
        XCTAssertTrue(store.deviceOnline("linux"))
        store.handle(.state(seq: 3, full: false, gcFloor: 0, rows: [], presence: ["linux": now]))
        XCTAssertFalse(store.deviceOnline("mac"), "conn_presence state snapshot is authoritative")
        XCTAssertTrue(store.deviceOnline("linux"))

        // Switching legacyPeers -> true drops TTL back to 45s immediately.
        now += 60_000
        XCTAssertTrue(store.deviceOnline("linux"), "60s old peer still online while relaxed")
        store.handle(.presenceMode(RegistryPresenceMode(connPresence: true, legacyPeers: true)))
        XCTAssertEqual(store.activePresenceTtlMs, 45_000)
        XCTAssertFalse(store.deviceOnline("linux"), "60s old peer falls under 45s TTL once legacyPeers=true")
        store.handle(.presence(device: "linux", at: now))
        now += 44_999
        XCTAssertTrue(store.deviceOnline("linux"))
        now += 1
        XCTAssertFalse(store.deviceOnline("linux"))

        // Disconnect resets presenceMode back to legacy default.
        store.handle(.presenceMode(RegistryPresenceMode(connPresence: true, legacyPeers: false)))
        XCTAssertEqual(store.activePresenceTtlMs, 180_000)
        store.handle(.disconnected)
        XCTAssertEqual(store.presenceMode, RegistryPresenceMode())
        XCTAssertEqual(store.activePresenceTtlMs, 45_000)
    }

    // MARK: Paged sync (`paged_sync` / `state_paged`) and 32 MiB ceilings

    func testTransportAndHttpPullLimitsAre32MiB() {
        XCTAssertEqual(RegistryClient.maxHttpPullBytes, 32 * 1024 * 1024)
        XCTAssertEqual(URLSessionWebSocketTransport.roomMaximumMessageSize, 32 * 1024 * 1024)
        let model = AppModel()
        let transport = model.roomTransport as? URLSessionWebSocketTransport
        XCTAssertEqual(transport?.maximumMessageSize, 32 * 1024 * 1024)
    }

    func testStatePagedFrameDecoding() throws {
        let full = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"state_paged","seq":909377,"full":true,"gcFloor":624399}"#.utf8))
        guard case .statePaged(let seq, let isFull, let gcFloor) = full else {
            return XCTFail("expected .statePaged")
        }
        XCTAssertEqual(seq, 909_377)
        XCTAssertTrue(isFull)
        XCTAssertEqual(gcFloor, 624_399)

        let delta = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"state_paged","seq":42,"full":false}"#.utf8))
        guard case .statePaged(let dSeq, let dFull, let dGc) = delta else {
            return XCTFail("expected .statePaged")
        }
        XCTAssertEqual(dSeq, 42)
        XCTAssertFalse(dFull)
        XCTAssertEqual(dGc, 0)
    }

    func testStatePagedHandoffPausesHelloDeadlinePagesFullAndReHellosOnSameSocket() async throws {
        let localClock = ManualRoomClock()
        let localTransport = FakeWebSocketTransport()
        let doc = RegistryDoc(deviceId: "ipad")
        // Seed stale cursor=1 (< gcFloor=5) so client is non-cold and dials WS first.
        doc.applyState(seq: 1, full: true, gcFloor: 0, rows: [])

        final class QueryBox: @unchecked Sendable {
            private let lock = NSLock()
            var queries: [RegistryPullQuery] = []
            func record(_ q: RegistryPullQuery) { lock.withLock { queries.append(q) } }
            var snapshot: [RegistryPullQuery] { lock.withLock { queries } }
        }
        let recorded = QueryBox()

        let page1JSON = """
            {"seq":10,"full":true,"gcFloor":5,"rows":[
              {"kind":"chats","id":"c-01","seq":10,"deleted":false,"fields":{"id":"c-01","deviceId":"mac","title":"Old 1"},"clocks":{"id":"1-000001-mac","deviceId":"1-000001-mac","title":"1-000001-mac"}}
            ],"presence":{"mac":1000},"hasMore":true,"nextAfterKind":"chats","nextAfterId":"c-01"}
            """
        let page2JSON = """
            {"seq":11,"full":true,"gcFloor":5,"rows":[
              {"kind":"chats","id":"c-02","seq":10,"deleted":false,"fields":{"id":"c-02","deviceId":"mac","title":"Chat 2"},"clocks":{"id":"2-000001-mac","deviceId":"2-000001-mac","title":"2-000001-mac"}}
            ],"presence":{"mac":1000},"hasMore":false}
            """

        // Gate page 2 behind a continuation so we can advance clock past 15s helloDeadline
        // while paging is in flight and prove the socket does NOT time out!
        final class Gate: @unchecked Sendable {
            private let lock = NSLock()
            private var cont: CheckedContinuation<Void, Never>?
            private var opened = false
            func wait() async {
                await withCheckedContinuation { c in
                    var ready = false
                    lock.withLock {
                        if opened { ready = true } else { cont = c }
                    }
                    if ready { c.resume() }
                }
            }
            func open() {
                let c: CheckedContinuation<Void, Never>? = lock.withLock {
                    opened = true
                    let out = cont
                    cont = nil
                    return out
                }
                c?.resume()
            }
        }
        let page2Gate = Gate()
        let okResponse = HTTPURLResponse(
            url: URL(string: "https://edge.test/registry/org/rows")!,
            statusCode: 200, httpVersion: nil, headerFields: nil)!

        let events = EventLog()
        let localClient = RegistryClient(
            device: "ipad",
            urlProvider: { URL(string: "wss://edge.test/registry/org/ws") },
            rowsPageRequest: { query in
                recorded.record(query)
                var url = URL(string: "https://edge.test/registry/org/rows")!
                var items: [URLQueryItem] = []
                if let ak = query.afterKind { items.append(URLQueryItem(name: "afterKind", value: ak)) }
                if let ai = query.afterId { items.append(URLQueryItem(name: "afterId", value: ai)) }
                if let since = query.since { items.append(URLQueryItem(name: "since", value: String(since))) }
                if query.paged { items.append(URLQueryItem(name: "paged", value: "1")) }
                url.append(queryItems: items)
                return URLRequest(url: url)
            },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { doc.helloCursor },
                takePushable: { [] },
                resetPushable: {},
                acknowledge: { _, _ in },
                event: { event in
                    events.append(event)
                    if case .state(let seq, let full, let gcFloor, let rows, _) = event {
                        doc.applyState(seq: seq, full: full, gcFloor: gcFloor, rows: rows)
                    }
                }),
            transport: localTransport,
            clock: localClock,
            httpFetch: { request in
                let hasAfter = request.url?.query()?.contains("afterKind=chats") == true
                if hasAfter {
                    await page2Gate.wait()
                    return (Data(page2JSON.utf8), okResponse)
                }
                return (Data(page1JSON.utf8), okResponse)
            })

        await localClient.start()
        try await waitUntil("initial hello never sent") {
            localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        let socket = try localTransport.socket(at: 0)
        // Server responds with state_paged -> client begins HTTPS paged pull.
        socket.deliver(.string(#"{"t":"state_paged","seq":10,"full":true,"gcFloor":5}"#))
        try await waitUntil("page 2 request reached gate") { recorded.snapshot.count == 2 }

        // Advance 20s (> 15s helloDeadlineNs) with keepalive pong: hello deadline is paused!
        for _ in 0..<20 {
            await tick(localClock)
            socket.deliver(.string("pong"))
        }
        XCTAssertNil(socket.closeCode, "socket must stay open while paged HTTPS pull is in flight")
        XCTAssertEqual(localTransport.sockets.count, 1)

        // Release page 2 -> client applies atomically at baseSeq=10 and re-sends hello(cursor: 10) on SAME socket.
        page2Gate.open()
        try await waitUntil("second hello with cursor 10 sent on same socket") {
            socket.sentStrings.filter { $0.contains(#""t":"hello""#) }.count == 2
        }
        let secondHello = try XCTUnwrap(socket.sentStrings.filter { $0.contains(#""t":"hello""#) }.last)
        XCTAssertTrue(secondHello.contains(#""cursor":10"#), secondHello)
        XCTAssertEqual(localTransport.sockets.count, 1, "re-hello must stay on same WebSocket")

        // Server answers second hello with delta catching up concurrent write at seq=11.
        socket.deliver(
            .string(
                """
                {"t":"state","seq":11,"full":false,"gcFloor":5,"rows":[
                  {"kind":"chats","id":"c-01","seq":11,"deleted":false,"fields":{"id":"c-01","deviceId":"mac","title":"Updated 1"},"clocks":{"id":"1-000001-mac","deviceId":"1-000001-mac","title":"9-000001-mac"}}
                ],"presence":{"mac":2000},"connPresence":true,"legacyPeers":false}
                """))
        await eventually("joined after re-hello") { events.count("connected") == 1 }
        XCTAssertEqual(doc.helloCursor, 11)
        XCTAssertEqual(doc.overlayRow(kind: "chats", id: "c-01")?.fields["title"]?.stringValue, "Updated 1")
        XCTAssertEqual(doc.overlayRow(kind: "chats", id: "c-02")?.fields["title"]?.stringValue, "Chat 2")

        await localClient.stop()
    }

    func testPagedPullRetriesOnGcFloorJumpHandlesDeltaPagesAndLegacySinglePage() async throws {
        let localClock = ManualRoomClock()
        let localTransport = FakeWebSocketTransport()
        let doc = RegistryDoc(deviceId: "ipad")
        let okResponse = HTTPURLResponse(
            url: URL(string: "https://edge.test/registry/org/rows")!,
            statusCode: 200, httpVersion: nil, headerFields: nil)!

        final class FetchScript: @unchecked Sendable {
            private let lock = NSLock()
            var responses: [String]
            var calls = 0
            init(_ responses: [String]) { self.responses = responses }
            func next() -> String {
                lock.withLock {
                    let idx = min(calls, responses.count - 1)
                    calls += 1
                    return responses[idx]
                }
            }
            var callCount: Int { lock.withLock { calls } }
        }

        // Attempt 1: page 1 (baseSeq=10), page 2 has gcFloor=11 (> baseSeq) -> restart!
        // Attempt 2: page 1 (baseSeq=12, hasMore=false) -> succeeds!
        let fullScript = FetchScript([
            #"{"seq":10,"full":true,"gcFloor":5,"rows":[{"kind":"chats","id":"a","seq":10,"deleted":false,"fields":{"id":"a"},"clocks":{"id":"1-000001-m"}}],"presence":{},"hasMore":true,"nextAfterKind":"chats","nextAfterId":"a"}"#,
            #"{"seq":11,"full":true,"gcFloor":11,"rows":[],"presence":{},"hasMore":false}"#,
            #"{"seq":12,"full":true,"gcFloor":11,"rows":[{"kind":"chats","id":"b","seq":12,"deleted":false,"fields":{"id":"b"},"clocks":{"id":"2-000001-m"}}],"presence":{},"hasMore":false}"#,
        ])

        let client1 = RegistryClient(
            device: "ipad",
            urlProvider: { nil },
            rowsPageRequest: { _ in URLRequest(url: URL(string: "https://edge.test/registry/org/rows")!) },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { doc.helloCursor }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in },
                event: { event in
                    if case .state(let seq, let full, let gcFloor, let rows, _) = event {
                        doc.applyState(seq: seq, full: full, gcFloor: gcFloor, rows: rows)
                    }
                }),
            transport: localTransport, clock: localClock,
            httpFetch: { _ in (Data(fullScript.next().utf8), okResponse) })

        await client1.pullSync()
        XCTAssertEqual(fullScript.callCount, 3)
        XCTAssertEqual(doc.helloCursor, 12)
        XCTAssertNil(doc.overlayRow(kind: "chats", id: "a"))
        XCTAssertNotNil(doc.overlayRow(kind: "chats", id: "b"))
        await client1.stop()

        // Delta pagination (2 pages advancing nextSince 12 -> 13 -> 14), plus legacy Edge omitting `hasMore`.
        let deltaScript = FetchScript([
            #"{"seq":13,"full":false,"gcFloor":11,"rows":[{"kind":"chats","id":"d1","seq":13,"deleted":false,"fields":{"id":"d1"},"clocks":{"id":"3-000001-m"}}],"presence":{},"hasMore":true,"nextSince":13}"#,
            #"{"seq":14,"full":false,"gcFloor":11,"rows":[{"kind":"chats","id":"d2","seq":14,"deleted":false,"fields":{"id":"d2"},"clocks":{"id":"4-000001-m"}}],"presence":{},"hasMore":false}"#,
            // Legacy Edge response without hasMore/nextSince:
            #"{"seq":15,"full":false,"gcFloor":11,"rows":[{"kind":"chats","id":"leg","seq":15,"deleted":false,"fields":{"id":"leg"},"clocks":{"id":"5-000001-m"}}],"presence":{}}"#,
        ])
        let client2 = RegistryClient(
            device: "ipad",
            urlProvider: { nil },
            rowsPageRequest: { _ in URLRequest(url: URL(string: "https://edge.test/registry/org/rows")!) },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { doc.helloCursor }, takePushable: { [] }, resetPushable: {},
                acknowledge: { _, _ in },
                event: { event in
                    if case .state(let seq, let full, let gcFloor, let rows, _) = event {
                        doc.applyState(seq: seq, full: full, gcFloor: gcFloor, rows: rows)
                    }
                }),
            transport: localTransport, clock: localClock,
            httpFetch: { _ in (Data(deltaScript.next().utf8), okResponse) })

        await client2.pullSync()
        XCTAssertEqual(deltaScript.callCount, 2)
        XCTAssertEqual(doc.helloCursor, 14)
        XCTAssertNotNil(doc.overlayRow(kind: "chats", id: "d1"))
        XCTAssertNotNil(doc.overlayRow(kind: "chats", id: "d2"))

        await client2.pullSync()
        XCTAssertEqual(deltaScript.callCount, 3)
        XCTAssertEqual(doc.helloCursor, 15)
        XCTAssertNotNil(doc.overlayRow(kind: "chats", id: "leg"))
        await client2.stop()
    }

    // MARK: WorkspaceStore.deviceOnline Observation tracking

    func testWorkspaceStoreDeviceOnlineObservationFiresOnTransitionsAndSkipsSteadyStateHeartbeats() {
        var now: Int64 = 1_000_000
        let config = AppConfig(
            edgeURL: URL(string: "http://localhost:1")!, mode: .dev, userId: "u", orgId: "o",
            deviceId: "ipad", deviceName: "iPad", devBearer: "dev")
        let store = WorkspaceStore(config: config)
        store.clockMs = { now }

        func trackOnline(_ deviceId: String, during action: () -> Void) -> (before: Bool, invalidated: Bool) {
            var invalidated = false
            let before = withObservationTracking {
                store.deviceOnline(deviceId)
            } onChange: {
                invalidated = true
            }
            action()
            return (before, invalidated)
        }

        // 1. Offline -> online via `.presence` MUST notify SwiftUI observers.
        let cameOnline = trackOnline("mac") {
            store.handle(.presence(device: "mac", at: now))
        }
        XCTAssertFalse(cameOnline.before)
        XCTAssertTrue(cameOnline.invalidated, "offline -> online must invalidate deviceOnline observer")
        XCTAssertTrue(store.deviceOnline("mac"))

        // 2. Steady-state heartbeat renewal for an already-online peer MUST NOT invalidate observers.
        now += 15_000
        let heartbeat = trackOnline("mac") {
            store.handle(.presence(device: "mac", at: now))
        }
        XCTAssertTrue(heartbeat.before)
        XCTAssertFalse(heartbeat.invalidated, "steady-state heartbeat must not cause redundant SwiftUI redraws")

        // 3. Online -> offline via `.presenceGone` MUST notify SwiftUI observers immediately.
        let wentGone = trackOnline("mac") {
            store.handle(.presenceGone(device: "mac", at: now))
        }
        XCTAssertTrue(wentGone.before)
        XCTAssertTrue(wentGone.invalidated, "presenceGone must invalidate deviceOnline observer")
        XCTAssertFalse(store.deviceOnline("mac"))

        // 4. `.presenceMode` tightening TTL (180s -> 45s) dropping a 60s-old peer MUST invalidate.
        store.handle(.presenceMode(RegistryPresenceMode(connPresence: true, legacyPeers: false)))
        store.handle(.presence(device: "mac", at: now))
        now += 60_000
        let ttlTightened = trackOnline("mac") {
            store.handle(.presenceMode(RegistryPresenceMode(connPresence: true, legacyPeers: true)))
        }
        XCTAssertTrue(ttlTightened.before)
        XCTAssertTrue(ttlTightened.invalidated, "mode switch expiring peer must invalidate observer")
        XCTAssertFalse(store.deviceOnline("mac"))
    }
}

/// Counts HTTPS rows pulls from any isolation.
final class PullCount: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func add() { lock.withLock { count += 1 } }
}
