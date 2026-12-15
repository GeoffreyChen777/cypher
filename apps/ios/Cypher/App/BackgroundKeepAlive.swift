// Short-background keep-alive coordinator for iOS: holds a UIKit background
// task (~25-30s) while signed in so room WebSockets stay live across quick app
// switches (2FA codes, replying to a message). When iOS expires the task before
// foregrounding, it flushes docs once more and marks suspension so the next
// foreground immediately tears down dead sockets instead of waiting out probe
// deadlines.

import Darwin
import Foundation
import UIKit
import os

private let lifecycleLog = Logger(subsystem: "ai.mvp-lab.cypher.ios", category: "lifecycle")

/// Opaque handle returned by `BackgroundTaskDriver.begin`.
struct BackgroundTaskToken: Equatable, Hashable, Sendable {
    let rawValue: Int
}

/// Injectable seam over `UIApplication.beginBackgroundTask` / `endBackgroundTask`.
@MainActor
protocol BackgroundTaskDriver: AnyObject {
    func begin(name: String, expirationHandler: @escaping @Sendable () -> Void) -> BackgroundTaskToken?
    func end(_ token: BackgroundTaskToken)
}

@MainActor
final class UIKitBackgroundTaskDriver: BackgroundTaskDriver {
    func begin(name: String, expirationHandler: @escaping @Sendable () -> Void) -> BackgroundTaskToken? {
        let identifier = UIApplication.shared.beginBackgroundTask(
            withName: name,
            expirationHandler: expirationHandler)
        guard identifier != .invalid else { return nil }
        return BackgroundTaskToken(rawValue: identifier.rawValue)
    }

    func end(_ token: BackgroundTaskToken) {
        let identifier = UIBackgroundTaskIdentifier(rawValue: token.rawValue)
        guard identifier != .invalid else { return }
        UIApplication.shared.endBackgroundTask(identifier)
    }
}

/// Continuous monotonic (advances across device sleep) + wall clock seam so
/// unit tests can drive short switches, long switches, and wall-clock jumps
/// deterministically without sleeping.
protocol BackgroundKeepAliveClock: Sendable {
    /// Continuous monotonic nanoseconds (`CLOCK_MONOTONIC` advances during sleep).
    func monotonicNowNs() -> UInt64
    /// Current wall clock date (used to detect large system-clock jumps).
    func wallNow() -> Date
}

struct SystemBackgroundKeepAliveClock: BackgroundKeepAliveClock {
    func monotonicNowNs() -> UInt64 {
        clock_gettime_nsec_np(CLOCK_MONOTONIC)
    }

    func wallNow() -> Date {
        Date()
    }
}

/// Coordinates UIKit's short background grace window (`beginBackgroundTask`)
/// and decides on foreground whether rooms stayed live (Case A) or must be
/// torn down and redialed immediately after suspension (Case B).
@MainActor
final class BackgroundKeepAlive {
    nonisolated static let taskName = "cypher.room-keepalive"
    /// Longest background interval still treated as live when iOS did not fire
    /// an expiration handler. Matches `RoomSocketLifecycle.Timing.silenceLeaseNs`
    /// (45s): real iOS background tasks expire around 25-30s, so anything past
    /// this almost certainly involved suspension or a stale transport lease.
    nonisolated static let defaultMaxKeepAliveNs: UInt64 = 45_000_000_000
    /// Tolerated backward wall-clock slew (e.g., minor NTP adjustment) before
    /// treating the clock jump as suspicious enough to redial cleanly.
    nonisolated static let defaultMaxBackwardWallJumpSeconds: TimeInterval = 5

    struct ForegroundResult: Equatable, Sendable {
        /// True when the process was genuinely suspended (or cannot be assumed
        /// to have stayed live) and sockets should tear down and redial now.
        let afterSuspension: Bool
        /// True if iOS invoked the background task expiration handler.
        let didExpire: Bool
        /// True if this transition returned from `.background` (as opposed to
        /// cold launch, `.inactive`, or a manual retry while foregrounded).
        let wasBackgrounded: Bool
    }

    private let driver: any BackgroundTaskDriver
    private let clock: any BackgroundKeepAliveClock
    private let maxKeepAliveNs: UInt64
    private let maxBackwardWallJumpSeconds: TimeInterval

    /// Incremented on every background entry, foreground return, and reset so
    /// a late expiration callback from an earlier cycle is ignored.
    private var generation: UInt64 = 0
    private var activeToken: BackgroundTaskToken?
    private var activeOnExpire: (@MainActor () -> Void)?
    private(set) var isBackgrounded = false
    /// Whether the current or most recent background cycle expired before
    /// foregrounding. Cleared on the next `didEnterBackground` or `reset`.
    private(set) var didExpire = false
    private var taskGranted = false
    private(set) var backgroundedAtMonotonicNs: UInt64?
    private(set) var backgroundedAtWall: Date?

    var hasActiveTask: Bool { activeToken != nil }

    init(
        driver: (any BackgroundTaskDriver)? = nil,
        clock: any BackgroundKeepAliveClock = SystemBackgroundKeepAliveClock(),
        maxKeepAliveNs: UInt64 = defaultMaxKeepAliveNs,
        maxBackwardWallJumpSeconds: TimeInterval = defaultMaxBackwardWallJumpSeconds
    ) {
        self.driver = driver ?? UIKitBackgroundTaskDriver()
        self.clock = clock
        self.maxKeepAliveNs = maxKeepAliveNs
        self.maxBackwardWallJumpSeconds = maxBackwardWallJumpSeconds
    }

    /// Called when the app enters `.background`. Starts a background task only
    /// when `hasActiveRooms` is true (signed in with live rooms). `onExpire`
    /// runs synchronously on the main actor right before iOS suspends the
    /// process and MUST finish promptly without blocking.
    func didEnterBackground(hasActiveRooms: Bool, onExpire: @escaping @MainActor () -> Void) {
        guard hasActiveRooms else {
            endActiveTaskIfNeeded()
            isBackgrounded = false
            didExpire = false
            taskGranted = false
            backgroundedAtMonotonicNs = nil
            backgroundedAtWall = nil
            activeOnExpire = nil
            return
        }
        // Idempotent against duplicate `.background` transitions without an
        // intervening `.active`: keep the original timestamp and active task.
        guard !isBackgrounded else { return }

        generation &+= 1
        let expectedGeneration = generation
        isBackgrounded = true
        didExpire = false
        taskGranted = false
        backgroundedAtMonotonicNs = clock.monotonicNowNs()
        backgroundedAtWall = clock.wallNow()
        activeOnExpire = onExpire

        // iOS invokes the expiration handler synchronously on the main thread
        // shortly before suspending the process. Run synchronously so the final
        // flush and `endBackgroundTask` complete before returning to UIKit; if
        // invoked off-main (e.g., in a test), hop to main synchronously rather
        // than async-deferring past suspension.
        let token = driver.begin(name: Self.taskName) { [weak self] in
            let expire: @MainActor () -> Void = {
                self?.handleExpiration(generation: expectedGeneration)
            }
            if Thread.isMainThread {
                MainActor.assumeIsolated(expire)
            } else {
                DispatchQueue.main.sync {
                    MainActor.assumeIsolated(expire)
                }
            }
        }

        if let token {
            if generation == expectedGeneration, isBackgrounded, !didExpire {
                activeToken = token
                taskGranted = true
            } else {
                // Expiration, foregrounding, or reset raced synchronously inside begin().
                driver.end(token)
            }
        } else {
            taskGranted = false
            lifecycleLog.info("background keep-alive task not granted by OS; next foreground will redial")
        }
    }

    /// Called when the app returns to `.active` (or on a manual Retry tap).
    /// Ends any still-active background task cleanly and classifies the return.
    func didBecomeActive() -> ForegroundResult {
        guard isBackgrounded else {
            endActiveTaskIfNeeded()
            return ForegroundResult(afterSuspension: false, didExpire: false, wasBackgrounded: false)
        }

        let expired = didExpire
        let granted = taskGranted
        let startedMono = backgroundedAtMonotonicNs
        let startedWall = backgroundedAtWall

        // Advance generation and end any active task before returning so a
        // racing expiration callback becomes a no-op.
        generation &+= 1
        isBackgrounded = false
        taskGranted = false
        backgroundedAtMonotonicNs = nil
        backgroundedAtWall = nil
        activeOnExpire = nil
        endActiveTaskIfNeeded()

        if expired {
            return ForegroundResult(afterSuspension: true, didExpire: true, wasBackgrounded: true)
        }
        if !granted {
            return ForegroundResult(afterSuspension: true, didExpire: false, wasBackgrounded: true)
        }

        let nowMono = clock.monotonicNowNs()
        let monoElapsedNs = startedMono.map { nowMono >= $0 ? nowMono - $0 : maxKeepAliveNs } ?? maxKeepAliveNs
        let nowWall = clock.wallNow()
        let maxKeepAliveSeconds = Double(maxKeepAliveNs) / 1_000_000_000
        let wallElapsed = startedWall.map { nowWall.timeIntervalSince($0) } ?? maxKeepAliveSeconds

        // Even if iOS never fired expiration, treat an unusually long elapsed
        // duration or a large wall-clock jump as a likely suspension so stale
        // sockets are torn down and redialed instead of lingering.
        let anomalousElapsed =
            monoElapsedNs >= maxKeepAliveNs
            || wallElapsed >= maxKeepAliveSeconds
            || wallElapsed < -maxBackwardWallJumpSeconds
        if anomalousElapsed {
            lifecycleLog.info(
                "foregrounded without expiration after anomalous interval (mono=\(monoElapsedNs / 1_000_000)ms, wall=\(Int(wallElapsed))s); redialing"
            )
        }
        return ForegroundResult(afterSuspension: anomalousElapsed, didExpire: false, wasBackgrounded: true)
    }

    /// Sign-out hygiene: end any active task and clear background state.
    func reset() {
        generation &+= 1
        endActiveTaskIfNeeded()
        isBackgrounded = false
        didExpire = false
        taskGranted = false
        backgroundedAtMonotonicNs = nil
        backgroundedAtWall = nil
        activeOnExpire = nil
    }

    private func handleExpiration(generation expectedGeneration: UInt64) {
        // Idempotent guard: safe if invoked twice or raced with foreground/reset.
        guard generation == expectedGeneration, isBackgrounded, !didExpire else { return }
        didExpire = true
        let token = activeToken
        activeToken = nil
        let onExpire = activeOnExpire
        activeOnExpire = nil
        lifecycleLog.info("background keep-alive expired; flushing docs before suspension")
        defer {
            if let token {
                driver.end(token)
            }
        }
        onExpire?()
    }

    private func endActiveTaskIfNeeded() {
        guard let token = activeToken else { return }
        activeToken = nil
        driver.end(token)
    }
}
