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

    private func open() async -> FakeWebSocket {
        await client.start()
        await eventually { transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true }
        return transport.sockets[0]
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
    private func expectRedial(after delayMs: UInt64, sockets expected: Int) async {
        await eventually("backoff timer of \(delayMs)ms never armed") { clock.hasSleeper(lasting: delayMs * Self.ms) }
        clock.advance(nanoseconds: (delayMs - 1) * Self.ms)
        await settle()
        XCTAssertEqual(transport.sockets.count, expected - 1, "redialed before \(delayMs)ms")
        clock.advance(nanoseconds: Self.ms)
        await eventually("no redial after \(delayMs)ms") { transport.sockets.count == expected }
    }

    private func probes(_ socket: FakeWebSocket) -> Int {
        socket.sentStrings.filter { $0.contains(#""t":"probe""#) }.count
    }

    func testUnansweredHelloRedialsAfterItsDeadline() async {
        let socket = await open()
        await advance(seconds: 14)
        XCTAssertNil(socket.closeCode)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
        XCTAssertGreaterThanOrEqual(log.count("disconnected"), 1)
        await expectRedial(after: 250, sockets: 2)
    }

    func testUnansweredProbeRedialsAfterItsDeadline() async {
        let socket = await open()
        await join(socket)
        await client.kick()
        XCTAssertEqual(probes(socket), 1)
        await advance(seconds: 9)
        XCTAssertNil(socket.closeCode)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
    }

    func testAnsweredProbeKeepsTheSession() async {
        let socket = await open()
        await join(socket)
        await client.kick()
        socket.deliver(.string(#"{"t":"probe-ok"}"#))
        await settle()
        await advance(seconds: 12)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)
    }

    func testBackoffDoublesPerFailureAndResetsOnJoin() async {
        let first = await open()
        first.fail()
        await expectRedial(after: 250, sockets: 2)
        transport.sockets[1].fail()
        await expectRedial(after: 500, sockets: 3)
        let third = transport.sockets[2]
        await eventually { third.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        await join(third)
        third.fail()
        await expectRedial(after: 250, sockets: 4)
    }

    func testKickRedialsAnUnjoinedSessionImmediately() async {
        _ = await open()
        await client.kick()
        await eventually { transport.sockets.count == 2 }
    }

    func testFramesFromASupersededSocketAreIgnored() async {
        let first = await open()
        await client.kick()
        await eventually { transport.sockets.count == 2 }
        let second = transport.sockets[1]
        first.deliver(.string(Self.state))
        await settle()
        XCTAssertEqual(log.count("connected"), 0, "a stale socket's state must not join")
        XCTAssertNil(second.closeCode)
        XCTAssertEqual(transport.sockets.count, 2)
    }

    func testKickProbesAJoinedSessionOnce() async {
        let socket = await open()
        await join(socket)
        await client.kick()
        await client.kick()
        await settle()
        XCTAssertEqual(probes(socket), 1, "an outstanding probe is already policed")
        XCTAssertEqual(transport.sockets.count, 1)
    }

    func testKickRestartsBackoff() async {
        let first = await open()
        first.fail()
        await expectRedial(after: 250, sockets: 2)
        transport.sockets[1].fail()
        await eventually { clock.hasSleeper(lasting: 500 * Self.ms) }
        await client.kick()
        await eventually { transport.sockets.count == 3 }
        transport.sockets[2].fail()
        await expectRedial(after: 250, sockets: 4)
    }

    func testDeadlineTeardownRedialsOnce() async {
        let socket = await open()
        await advance(seconds: 14)
        await advance(upTo: 3) { socket.closeCode == .abnormalClosure }
        await expectRedial(after: 250, sockets: 2)
        clock.advance(nanoseconds: 1_000 * Self.ms)
        await settle()
        XCTAssertEqual(transport.sockets.count, 2, "the torn-down socket's own error must not redial again")
        XCTAssertEqual(log.count("disconnected"), 1)
    }

    func testKickDuringBackoffDialsOnce() async {
        let first = await open()
        first.fail()
        await eventually { clock.hasSleeper(lasting: 250 * Self.ms) }
        await client.kick()
        await eventually { transport.sockets.count == 2 }
        clock.advance(nanoseconds: 300 * Self.ms)
        await settle()
        XCTAssertEqual(transport.sockets.count, 2, "the superseded backoff timer must not dial again")
        XCTAssertNil(transport.sockets[1].closeCode)
    }

    func testRedialClosesTheSupersededSocket() async {
        let first = await open()
        await client.kick()
        await eventually { transport.sockets.count == 2 }
        XCTAssertNotNil(first.closeCode, "a replaced socket must be closed, not leaked")
        await settle()
        XCTAssertEqual(log.count("disconnected"), 0)
        XCTAssertNil(transport.sockets[1].closeCode)
    }

    // MARK: Chain-head pushes (T1, docs/design/do-cost.md)

    func testHelloDeclaresTheTrustAndE2e1Capabilities() async {
        let socket = await open()
        let hello = socket.sentStrings.first { $0.contains(#""t":"hello""#) } ?? ""
        XCTAssertTrue(hello.contains(#""caps":["trust","e2e1"]"#), hello)
    }

    func testStateTrustAndTrustFramesBecomeTrustEvents() async {
        let socket = await open()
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

    func testAStateWithoutTrustReportsNoHead() async {
        // An older Worker: no `state.trust`, so DeviceTrustStore keeps polling.
        let socket = await open()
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
        await eventually("first poll never armed") { clock.hasSleeper(lasting: Self.firstPollNs) }
        await settle()
        XCTAssertEqual(pulls.value, 0, "no pull beside the dial")
        clock.advance(nanoseconds: Self.firstPollNs)
        await eventually("an unanswered hello gets its pull at 1.5 s") { pulls.value == 1 }
        await warm.stop()
    }

    func testAJoinInsideTheHedgeNeverPolls() async {
        let (warm, pulls) = countingClient(cursor: 7)
        await warm.start()
        await eventually { transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true }
        await join(transport.sockets[0])
        await eventually("first poll never armed") { clock.hasSleeper(lasting: Self.firstPollNs) }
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

    func testKickAfterSuspensionImmediatelyRedialsJoinedSessionAndResetsPushable() async {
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
        await eventually { localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true }
        let first = localTransport.sockets[0]
        first.deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 1 }

        await localClient.kick(afterSuspension: true)
        await eventually("post-suspension kick did not redial immediately") { localTransport.sockets.count == 2 }
        XCTAssertEqual(resetCount.value, 1, "in-flight batches must become pushable again before redial")
        XCTAssertEqual(first.closeCode, .goingAway)
        XCTAssertEqual(probes(first), 0, "suspended socket must be torn down directly, not probed")

        let second = localTransport.sockets[1]
        await eventually { second.sentStrings.contains { $0.contains(#""t":"hello""#) } }
        second.deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 2 }
        XCTAssertEqual(localLog.count("disconnected"), 0, "fast post-suspension redial must not flash disconnected")
        await localClient.stop()
    }

    func testKickAfterSuspensionSurfacesDisconnectedWhenGraceWindowExpires() async {
        let graceNs = RoomSocketLifecycle<RegistryClient>.Timing().reconnectGraceNs
        let first = await open()
        await join(first)

        await client.kick(afterSuspension: true)
        await eventually { transport.sockets.count == 2 }
        await eventually("reconnect grace timer never armed") { clock.hasSleeper(lasting: graceNs) }

        clock.advance(nanoseconds: graceNs - 1)
        await settle()
        XCTAssertEqual(log.count("disconnected"), 0)

        clock.advance(nanoseconds: 1)
        await eventually("grace expiry must surface disconnected") { log.count("disconnected") == 1 }
    }

    func testKickAfterSuspensionSurfacesDisconnectedImmediatelyWhenFreshDialFails() async {
        let first = await open()
        await join(first)

        await client.kick(afterSuspension: true)
        await eventually { transport.sockets.count == 2 }
        let second = transport.sockets[1]
        await eventually { second.sentStrings.contains { $0.contains(#""t":"hello""#) } }

        // Immediate socket failure reports disconnected right away (no grace delay).
        second.fail()
        await eventually { log.count("disconnected") == 1 }
    }

    func testKickAfterSuspensionSurfacesDisconnectedImmediatelyWhenTokenUnavailable() async {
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
        await eventually { localTransport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true }
        localTransport.sockets[0].deliver(.string(Self.state))
        await eventually { localLog.count("connected") == 1 }

        toggle.enabled = false
        await localClient.kick(afterSuspension: true)
        await eventually("missing URL during post-suspension redial must report disconnected") {
            localLog.count("disconnected") == 1
        }
        await localClient.stop()
    }

    func testKickWithoutSuspensionPreservesJoinedSocket() async {
        let socket = await open()
        await join(socket)

        await client.kick(afterSuspension: false)
        await settle()
        XCTAssertEqual(probes(socket), 1)
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)
    }
}

/// Counts HTTPS rows pulls from any isolation.
final class PullCount: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func add() { lock.withLock { count += 1 } }
}
