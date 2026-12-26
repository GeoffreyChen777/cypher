// RegistryClient socket lifecycle against a fake transport and manual clock:
// hello and probe deadlines, backoff, the generation guard and kick().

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

    func testHelloDeclaresTheTrustE2e1AndNotifyCapabilities() async throws {
        let socket = try await open()
        let hello = socket.sentStrings.first { $0.contains(#""t":"hello""#) } ?? ""
        XCTAssertTrue(hello.contains(#""caps":["trust","e2e1","notify"]"#), hello)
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
        XCTAssertEqual(hello["caps"] as? [String], ["trust", "e2e1", "notify"])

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
            from: Data(#"{"t":"state","seq":1,"full":true,"rows":[],"notify":true}"#.utf8))
        if case .state(_, _, _, _, _, _, _, let notify) = stateWithNotify {
            XCTAssertTrue(notify)
        } else {
            XCTFail("expected state frame")
        }

        let stateLegacy = try JSONDecoder().decode(
            RegistryServerFrame.self,
            from: Data(#"{"t":"state","seq":1,"full":true,"rows":[]}"#.utf8))
        if case .state(_, _, _, _, _, _, _, let notify) = stateLegacy {
            XCTAssertFalse(notify)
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
}

/// Counts HTTPS rows pulls from any isolation.
final class PullCount: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func add() { lock.withLock { count += 1 } }
}
