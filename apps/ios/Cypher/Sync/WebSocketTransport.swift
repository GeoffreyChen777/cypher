// Injectable WebSocket and clock seams for the room clients (ChatRoomClient,
// RegistryClient) and the device relay client. Production uses URLSession and
// the system uptime clock; tests substitute in-memory fakes to drive the
// socket lifecycle.

import Foundation

/// One open WebSocket. `URLSessionWebSocketTask` conforms as-is.
protocol WebSocketConnection: AnyObject, Sendable {
    func send(_ message: URLSessionWebSocketTask.Message) async throws
    func receive() async throws -> URLSessionWebSocketTask.Message
    func cancel(with closeCode: URLSessionWebSocketTask.CloseCode, reason: Data?)
}

extension URLSessionWebSocketTask: WebSocketConnection {}

/// Opens (and starts) a WebSocket for a request.
protocol WebSocketTransport: Sendable {
    func open(_ request: URLRequest) -> any WebSocketConnection
}

struct URLSessionWebSocketTransport: WebSocketTransport {
    /// Ceiling for room WebSockets (RegistryRoom / ChatRoom) so full snapshots
    /// against older Edges never hit URLSession's 1 MiB default frame cap.
    static let roomMaximumMessageSize = 32 * 1024 * 1024

    /// The largest message the socket accepts; nil keeps URLSession's 1 MiB.
    var maximumMessageSize: Int?

    func open(_ request: URLRequest) -> any WebSocketConnection {
        let task = URLSession.shared.webSocketTask(with: request.liftingBearer())
        if let maximumMessageSize { task.maximumMessageSize = maximumMessageSize }
        task.resume()
        return task
    }
}

extension URLRequest {
    /// Room URLs name the bearer as a `token` query item. Move it into
    /// `Authorization` so it never appears in a URL on the wire or in the
    /// edge's request logs; the Rust dialer does the same
    /// (crates/net/src/dial.rs `lift_bearer`). An existing header wins, and the
    /// query item is dropped either way.
    func liftingBearer() -> URLRequest {
        guard let url,
            var components = URLComponents(url: url, resolvingAgainstBaseURL: false),
            let items = components.queryItems,
            let token = items.first(where: { $0.name == "token" })?.value
        else { return self }
        let kept = items.filter { $0.name != "token" }
        components.queryItems = kept.isEmpty ? nil : kept
        var request = self
        request.url = components.url ?? url
        if request.value(forHTTPHeaderField: "Authorization") == nil, !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        return request
    }
}

/// Identifies why a client timer is sleeping on `RoomClock`, so tests using
/// `ManualRoomClock` never confuse distinct timers that happen to share a
/// duration (for example the 1 s liveness tick and a 1000 ms backoff).
enum RoomClockTimer: Hashable, Sendable {
    case unspecified
    case poll
    case ping
    case liveness
    case reconnect
    case reconnectGrace
    case extra(Int)
    case quotaRetry
    case notifyTimeout
    case relayHandshake
    case relayRetry
    case relayCallTimeout
}

/// Monotonic time and sleeping for the socket timers.
protocol RoomClock: Sendable {
    /// Monotonic nanoseconds; only differences are meaningful.
    func now() -> UInt64
    /// Returns after `nanoseconds`, or early (without throwing) when the
    /// calling task is cancelled.
    func sleep(nanoseconds: UInt64, for timer: RoomClockTimer) async
}

extension RoomClock {
    func sleep(nanoseconds: UInt64) async {
        await sleep(nanoseconds: nanoseconds, for: .unspecified)
    }
}

struct SystemRoomClock: RoomClock {
    func now() -> UInt64 { DispatchTime.now().uptimeNanoseconds }
    func sleep(nanoseconds: UInt64, for timer: RoomClockTimer) async {
        try? await Task.sleep(nanoseconds: nanoseconds)
    }
}
