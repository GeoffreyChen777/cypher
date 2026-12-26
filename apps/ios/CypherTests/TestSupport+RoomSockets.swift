// In-memory WebSocket transport and manual clock for the room client
// lifecycle tests (ChatRoomClient, RegistryClient).

import Foundation
import XCTest
@testable import Cypher

/// A clock that only moves when the test advances it. Sleepers wake in
/// deadline order; a cancelled sleeper returns at once, like `Task.sleep`.
final class ManualRoomClock: RoomClock, @unchecked Sendable {
    private struct Sleeper {
        let id: UUID
        let duration: UInt64
        let deadline: UInt64
        let timer: RoomClockTimer
        let continuation: CheckedContinuation<Void, Never>
    }

    private let lock = NSLock()
    private var current: UInt64 = 1_000_000_000_000
    private var sleepers: [Sleeper] = []
    private var cancelled: Set<UUID> = []

    func now() -> UInt64 { lock.withLock { current } }

    func sleep(nanoseconds: UInt64, for timer: RoomClockTimer) async {
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                let wakeNow = lock.withLock { () -> Bool in
                    if cancelled.remove(id) != nil || nanoseconds == 0 { return true }
                    sleepers.append(
                        Sleeper(
                            id: id, duration: nanoseconds, deadline: current + nanoseconds, timer: timer,
                            continuation: continuation))
                    return false
                }
                if wakeNow { continuation.resume() }
            }
        } onCancel: {
            let sleeper = lock.withLock { () -> Sleeper? in
                guard let index = sleepers.firstIndex(where: { $0.id == id }) else {
                    cancelled.insert(id)
                    return nil
                }
                return sleepers.remove(at: index)
            }
            sleeper?.continuation.resume()
        }
    }

    /// Whether some task is asleep for exactly `nanoseconds` (and optionally
    /// for a specific timer kind) — lets a test wait until a specific timer is
    /// armed before moving time past it, without confusing distinct timers that
    /// happen to share a duration (such as the 1 s liveness tick and a 1000 ms
    /// reconnect backoff).
    func hasSleeper(lasting nanoseconds: UInt64, for timer: RoomClockTimer? = nil) -> Bool {
        lock.withLock {
            sleepers.contains { sleeper in
                sleeper.duration == nanoseconds && (timer == nil || sleeper.timer == timer)
            }
        }
    }

    func advance(nanoseconds: UInt64) {
        let due = lock.withLock { () -> [Sleeper] in
            current += nanoseconds
            let due = sleepers.filter { $0.deadline <= current }.sorted { $0.deadline < $1.deadline }
            sleepers.removeAll { $0.deadline <= current }
            return due
        }
        for sleeper in due { sleeper.continuation.resume() }
    }
}

struct FakeSocketClosed: Error {}

/// One fake socket: records what the client sends, lets the test deliver
/// frames or fail it, and fails a pending receive on cancel as URLSession does.
final class FakeWebSocket: WebSocketConnection, @unchecked Sendable {
    private let lock = NSLock()
    private var inbox: [URLSessionWebSocketTask.Message] = []
    private var waiter: CheckedContinuation<URLSessionWebSocketTask.Message, Error>?
    private var failed = false
    private var _sent: [URLSessionWebSocketTask.Message] = []
    private var _closeCode: URLSessionWebSocketTask.CloseCode?

    var sent: [URLSessionWebSocketTask.Message] { lock.withLock { _sent } }
    var closeCode: URLSessionWebSocketTask.CloseCode? { lock.withLock { _closeCode } }
    var sentStrings: [String] {
        sent.compactMap { if case .string(let text) = $0 { text } else { nil } }
    }
    var sentData: [Data] {
        sent.compactMap { if case .data(let data) = $0 { data } else { nil } }
    }

    func send(_ message: URLSessionWebSocketTask.Message) async throws {
        try lock.withLock {
            if failed { throw FakeSocketClosed() }
            _sent.append(message)
        }
    }

    func receive() async throws -> URLSessionWebSocketTask.Message {
        try await withCheckedThrowingContinuation { continuation in
            let result = lock.withLock { () -> Result<URLSessionWebSocketTask.Message, Error>? in
                if !inbox.isEmpty { return .success(inbox.removeFirst()) }
                if failed { return .failure(FakeSocketClosed()) }
                waiter = continuation
                return nil
            }
            if let result { continuation.resume(with: result) }
        }
    }

    func cancel(with closeCode: URLSessionWebSocketTask.CloseCode, reason: Data?) {
        lock.withLock { _closeCode = closeCode }
        fail()
    }

    func deliver(_ message: URLSessionWebSocketTask.Message) {
        let receiver = lock.withLock { () -> CheckedContinuation<URLSessionWebSocketTask.Message, Error>? in
            guard let waiter else {
                inbox.append(message)
                return nil
            }
            self.waiter = nil
            return waiter
        }
        receiver?.resume(returning: message)
    }

    /// The connection drops: a pending or later receive throws.
    func fail() {
        let receiver = lock.withLock { () -> CheckedContinuation<URLSessionWebSocketTask.Message, Error>? in
            failed = true
            defer { waiter = nil }
            return waiter
        }
        receiver?.resume(throwing: FakeSocketClosed())
    }
}

final class FakeWebSocketTransport: WebSocketTransport, @unchecked Sendable {
    private let lock = NSLock()
    private var _sockets: [FakeWebSocket] = []
    private var _requests: [URLRequest] = []

    var sockets: [FakeWebSocket] { lock.withLock { _sockets } }
    var requests: [URLRequest] { lock.withLock { _requests } }
    var last: FakeWebSocket? { sockets.last }

    func socket(at index: Int, file: StaticString = #filePath, line: UInt = #line) throws -> FakeWebSocket {
        let current = sockets
        return try XCTUnwrap(
            current.indices.contains(index) ? current[index] : nil,
            "expected socket at index \(index), have \(current.count)",
            file: file, line: line)
    }

    func open(_ request: URLRequest) -> any WebSocketConnection {
        let socket = FakeWebSocket()
        lock.withLock {
            _sockets.append(socket)
            _requests.append(request)
        }
        return socket
    }
}

/// Lets queued actor and task work run. The clients hop between their actor,
/// the main actor and detached timer tasks, so a few real milliseconds are
/// needed rather than a fixed number of yields.
@MainActor
func settle() async {
    for _ in 0..<10 { try? await Task.sleep(nanoseconds: 1_000_000) }
}

/// `waitUntil` for the room tests, which carry on after a failure it
/// records. Its own 10 s wall-clock loop failed a test once (CI, 2026-11-26):
/// the process stalled 11 s while it slept, and it gave up on waking without
/// checking the condition again; `waitUntil` checks once more past its
/// deadline, on the shared budget.
@MainActor
func eventually(
    _ message: @autoclosure () -> String = "condition never held", file: StaticString = #filePath,
    line: UInt = #line, _ condition: () async -> Bool
) async {
    try? await waitUntil(message(), file: file, line: line) { await condition() }
}

/// `RoomSocketLifecycle.Timing.livenessTickNs` (and `DeviceRelayClient.Timing.watchTickNs`).
let livenessTickNs: UInt64 = 1_000_000_000

/// Moves `clock` one liveness tick, once a tick is armed to wake on it. A
/// client still handling the last tick when the clock moves sleeps through
/// this one, so a test stepping toward a deadline could run out of steps
/// before any tick saw it. Skips the step once `done` holds: a session torn
/// down re-arms no tick.
@MainActor
func tick(_ clock: ManualRoomClock, unless done: () -> Bool = { false }) async {
    await eventually("liveness tick never re-armed") {
        clock.hasSleeper(lasting: livenessTickNs, for: .liveness) || done()
    }
    guard !done() else { return }
    clock.advance(nanoseconds: livenessTickNs)
    await settle()
}

/// Records what a client's delegate is told, on the main actor.
@MainActor
final class EventLog {
    private(set) var events: [String] = []
    func append(_ event: Any) { events.append(String(describing: event)) }
    func count(_ name: String) -> Int { events.filter { $0 == name }.count }
}
