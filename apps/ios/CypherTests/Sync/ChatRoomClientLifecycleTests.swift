// ChatRoomClient socket lifecycle against a fake transport and manual clock:
// hello and probe deadlines, backoff, and kick(), which unlike the registry's
// never redials over a handshake in flight.

import XCTest
@testable import Cypher

@MainActor
final class ChatRoomClientLifecycleTests: XCTestCase {
    @MainActor private final class Cursor {
        var value: UInt64 = 0
    }

    private let clock = ManualRoomClock()
    private let transport = FakeWebSocketTransport()
    private let log = EventLog()
    private var client: ChatRoomClient!

    private static let ms: UInt64 = 1_000_000
    private static let state = ChatWire.encode(
        ChatFrameType.state,
        header: [
            "headSeq": 0, "seqFloor": 0, "checkpointSeq": 0, "checkpointSize": 0, "rowCount": 0, "rowBytes": 0,
        ])
    private static let rowsDone = ChatWire.encode(ChatFrameType.rowsDone, header: [:])

    override func setUp() async throws {
        let log = log
        let cursor = Cursor()
        let delegate = ChatRoomClient.Delegate(
            cursor: { cursor.value },
            containsFrontier: { _ in true },
            applyCheckpoint: { _, _ in true },
            applyRow: { _, seq in cursor.value = seq },
            advanceCursor: { cursor.value = $0 },
            clampCursor: { cursor.value = $0 },
            setCursor: { cursor.value = $0 },
            event: { log.append($0) })
        client = ChatRoomClient(
            chatId: "chat", device: "phone",
            urlProvider: { URL(string: "wss://edge.test/chat2/chat/ws") },
            checkpointRequest: { nil }, rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, transport: transport, clock: clock)
    }

    override func tearDown() async throws {
        await client.stop()
    }

    private func kinds(_ socket: FakeWebSocket) -> [UInt8] {
        socket.sentData.compactMap { ChatWire.decode($0)?.kind }
    }

    private func probes(_ socket: FakeWebSocket) -> Int {
        kinds(socket).filter { $0 == ChatFrameType.probe }.count
    }

    private func waitForHello(_ socket: FakeWebSocket) async {
        await eventually { self.kinds(socket).contains(ChatFrameType.hello) }
    }

    private func open(file: StaticString = #filePath, line: UInt = #line) async throws -> FakeWebSocket {
        await client.start()
        try await waitUntil("initial socket never opened", file: file, line: line) { transport.sockets.count == 1 }
        let socket = try transport.socket(at: 0, file: file, line: line)
        await waitForHello(socket)
        return socket
    }

    /// Answers the hello; the client then requests rows (the backfill).
    private func answerHello(_ socket: FakeWebSocket) async {
        socket.deliver(.data(Self.state))
        await eventually { self.kinds(socket).contains(ChatFrameType.rowsReq) }
    }

    private func join(_ socket: FakeWebSocket) async {
        let joins = log.count("connected")
        await answerHello(socket)
        socket.deliver(.data(Self.rowsDone))
        await eventually { log.count("connected") == joins + 1 }
    }

    private func advance(seconds: Int) async {
        for _ in 0..<seconds {
            await tick(clock)
        }
    }

    private func advance(upTo seconds: Int, until condition: () -> Bool) async {
        for _ in 0..<seconds where !condition() {
            await tick(clock, unless: condition)
        }
        // The last step's tick may still be tearing the session down.
        await eventually("still waiting after \(seconds)s") { condition() }
    }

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
        socket.deliver(.data(ChatWire.encode(ChatFrameType.probeOk, header: [:])))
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
        await waitForHello(third)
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
        await waitForHello(fourth)
        await join(fourth)
        // Stayed connected for >= 30s: healthy session resets backoff to 250ms.
        clock.advance(nanoseconds: 30_000_000_000)
        fourth.fail()
        try await expectRedial(after: 250, sockets: 5)
    }

    func testKickNeverRedialsOverAHandshakeInFlight() async throws {
        let socket = try await open()
        await client.kick()
        await settle()
        XCTAssertEqual(transport.sockets.count, 1, "hello pending: its own deadline polices it")
        await answerHello(socket)
        await client.kick()
        await settle()
        XCTAssertEqual(transport.sockets.count, 1, "backfill pending: its own deadline polices it")
        XCTAssertNil(socket.closeCode)
    }

    func testKickDialsADeadSessionImmediately() async throws {
        let first = try await open()
        first.fail()
        await eventually { clock.hasSleeper(lasting: 250 * Self.ms, for: .reconnect) }
        await client.kick()
        await eventually { transport.sockets.count == 2 }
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

    func testKickAfterSuspensionImmediatelyRedialsJoinedSessionWithoutProbeWait() async throws {
        let first = try await open()
        await join(first)

        await client.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick did not dial immediately") { transport.sockets.count == 2 }
        XCTAssertEqual(first.closeCode, .goingAway)
        XCTAssertEqual(probes(first), 0, "suspended socket must be replaced directly, not probed")

        let second = try transport.socket(at: 1)
        await waitForHello(second)
        await join(second)
        XCTAssertEqual(log.count("disconnected"), 0, "fast post-suspension redial must not flash disconnected")
    }

    func testKickAfterSuspensionRedialsStalledHandshakeAndResetsBackoff() async throws {
        let first = try await open()
        first.fail()
        let second = try await expectRedial(after: 250, sockets: 2)
        await waitForHello(second)

        // Unlike `kick(afterSuspension: false)`, a post-suspension kick tears
        // down a stalled handshake immediately instead of waiting out 15s.
        await client.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick never dialed third socket") { transport.sockets.count == 3 }
        XCTAssertEqual(second.closeCode, .goingAway)

        // Backoff was reset to base (250ms, not 500ms).
        let third = try transport.socket(at: 2)
        await waitForHello(third)
        third.fail()
        try await expectRedial(after: 250, sockets: 4)
    }

    func testKickAfterSuspensionSurfacesDisconnectedWhenGraceWindowExpires() async throws {
        let graceNs = RoomSocketLifecycle<ChatRoomClient>.Timing().reconnectGraceNs
        let first = try await open()
        await join(first)

        await client.kick(afterSuspension: true)
        try await waitUntil("post-suspension kick never dialed second socket") { transport.sockets.count == 2 }
        await eventually("reconnect grace timer never armed") {
            clock.hasSleeper(lasting: graceNs, for: .reconnectGrace)
        }

        clock.advance(nanoseconds: graceNs - 1)
        await settle()
        XCTAssertEqual(log.count("disconnected"), 0, "must stay quiet inside grace window")

        clock.advance(nanoseconds: 1)
        await eventually("grace expiry must surface disconnected") { log.count("disconnected") == 1 }

        // Even if the hello later times out on the same generation, don't emit a duplicate disconnect.
        let second = try transport.socket(at: 1)
        await advance(upTo: 16) { second.closeCode == .abnormalClosure }
        await settle()
        XCTAssertEqual(log.count("disconnected"), 1)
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
        let cursor = Cursor()
        let delegate = ChatRoomClient.Delegate(
            cursor: { cursor.value },
            containsFrontier: { _ in true },
            applyCheckpoint: { _, _ in true },
            applyRow: { _, seq in cursor.value = seq },
            advanceCursor: { cursor.value = $0 },
            clampCursor: { cursor.value = $0 },
            setCursor: { cursor.value = $0 },
            event: { localLog.append($0) })
        let localTransport = FakeWebSocketTransport()
        let localClock = ManualRoomClock()
        let localClient = ChatRoomClient(
            chatId: "chat-offline", device: "phone",
            urlProvider: {
                toggle.enabled ? URL(string: "wss://edge.test/chat2/chat-offline/ws") : nil
            },
            checkpointRequest: { nil }, rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, transport: localTransport, clock: localClock)

        await localClient.start()
        try await waitUntil("local initial socket never opened") { localTransport.sockets.count == 1 }
        let first = try localTransport.socket(at: 0)
        await waitForHello(first)
        first.deliver(.data(Self.state))
        await eventually { self.kinds(first).contains(ChatFrameType.rowsReq) }
        first.deliver(.data(Self.rowsDone))
        await eventually { localLog.count("connected") == 1 }

        toggle.enabled = false
        await localClient.kick(afterSuspension: true)
        await eventually("missing URL during post-suspension redial must report disconnected") {
            localLog.count("disconnected") == 1
        }
        await localClient.stop()
    }
}
