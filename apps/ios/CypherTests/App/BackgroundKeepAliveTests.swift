// Deterministic unit tests for BackgroundKeepAlive (short-background task
// lifecycle, expiration idempotency, signed-out guard, anomalous elapsed/clock
// jumps) and WorkspaceStore's post-suspension presence grace window.

import Foundation
import XCTest
@testable import Cypher

@MainActor
private final class FakeBackgroundTaskDriver: BackgroundTaskDriver {
    var shouldGrant = true
    var expireSynchronouslyInBegin = false
    private var nextId = 1
    private(set) var begunNames: [String] = []
    private(set) var endedTokens: [BackgroundTaskToken] = []
    private var handlers: [BackgroundTaskToken: @Sendable () -> Void] = [:]

    func begin(name: String, expirationHandler: @escaping @Sendable () -> Void) -> BackgroundTaskToken? {
        begunNames.append(name)
        guard shouldGrant else { return nil }
        let token = BackgroundTaskToken(rawValue: nextId)
        nextId += 1
        handlers[token] = expirationHandler
        if expireSynchronouslyInBegin {
            expirationHandler()
        }
        return token
    }

    func end(_ token: BackgroundTaskToken) {
        endedTokens.append(token)
    }

    func triggerExpiration(for token: BackgroundTaskToken) {
        handlers[token]?()
    }
}

private final class ManualBackgroundClock: BackgroundKeepAliveClock, @unchecked Sendable {
    private let lock = NSLock()
    private var monoNs: UInt64 = 10_000_000_000
    private var wall: Date = Date(timeIntervalSince1970: 1_700_000_000)

    func monotonicNowNs() -> UInt64 { lock.withLock { monoNs } }
    func wallNow() -> Date { lock.withLock { wall } }

    func advance(seconds: TimeInterval) {
        lock.withLock {
            if seconds >= 0 {
                monoNs += UInt64(seconds * 1_000_000_000)
            }
            wall = wall.addingTimeInterval(seconds)
        }
    }

    func jumpWall(by seconds: TimeInterval) {
        lock.withLock {
            wall = wall.addingTimeInterval(seconds)
        }
    }
}

@MainActor
final class BackgroundKeepAliveTests: XCTestCase {
    private let driver = FakeBackgroundTaskDriver()
    private let clock = ManualBackgroundClock()
    private var keepAlive: BackgroundKeepAlive!

    override func setUp() async throws {
        keepAlive = BackgroundKeepAlive(driver: driver, clock: clock)
    }

    func testShortBackgroundReturnsBeforeExpirationWithoutSuspension() {
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: true) { expiredCount += 1 }

        XCTAssertEqual(driver.begunNames, [BackgroundKeepAlive.taskName])
        XCTAssertTrue(keepAlive.hasActiveTask)
        XCTAssertFalse(keepAlive.didExpire)
        XCTAssertNotNil(keepAlive.backgroundedAtMonotonicNs)
        XCTAssertNotNil(keepAlive.backgroundedAtWall)

        // Short 20s app switch (within ~25-30s keep-alive window).
        clock.advance(seconds: 20)
        let result = keepAlive.didBecomeActive()

        XCTAssertEqual(
            result,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: false, didExpire: false, wasBackgrounded: true))
        XCTAssertEqual(expiredCount, 0)
        XCTAssertEqual(driver.endedTokens, [BackgroundTaskToken(rawValue: 1)])
        XCTAssertFalse(keepAlive.hasActiveTask)
        XCTAssertFalse(keepAlive.didExpire)
    }

    func testExpirationFlushesEndsTaskIdempotentlyAndMarksSuspension() {
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: true) { expiredCount += 1 }
        let token = BackgroundTaskToken(rawValue: 1)

        // iOS expires the task before foregrounding; invoking twice must be a no-op.
        clock.advance(seconds: 28)
        driver.triggerExpiration(for: token)
        driver.triggerExpiration(for: token)

        XCTAssertTrue(keepAlive.didExpire)
        XCTAssertEqual(expiredCount, 1)
        XCTAssertEqual(driver.endedTokens, [token])
        XCTAssertFalse(keepAlive.hasActiveTask)

        // Foregrounding later sees suspension and does NOT end the task twice.
        clock.advance(seconds: 120)
        let result = keepAlive.didBecomeActive()

        XCTAssertEqual(
            result,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: true, didExpire: true, wasBackgrounded: true))
        XCTAssertEqual(driver.endedTokens, [token])
        XCTAssertTrue(keepAlive.didExpire)

        // A subsequent foreground call without backgrounding is non-disruptive.
        let second = keepAlive.didBecomeActive()
        XCTAssertEqual(
            second,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: false, didExpire: false, wasBackgrounded: false))
    }

    func testLateExpirationAfterForegroundIsIgnored() {
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: true) { expiredCount += 1 }
        let token = BackgroundTaskToken(rawValue: 1)

        clock.advance(seconds: 10)
        let result = keepAlive.didBecomeActive()
        XCTAssertFalse(result.afterSuspension)
        XCTAssertEqual(driver.endedTokens, [token])

        // Racing expiration callback from the already-ended background task.
        driver.triggerExpiration(for: token)

        XCTAssertEqual(expiredCount, 0)
        XCTAssertFalse(keepAlive.didExpire)
        XCTAssertEqual(driver.endedTokens, [token])
    }

    func testSignedOutAndDemoModeDoNotStartBackgroundTask() {
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: false) { expiredCount += 1 }

        XCTAssertTrue(driver.begunNames.isEmpty)
        XCTAssertFalse(keepAlive.hasActiveTask)
        let result = keepAlive.didBecomeActive()
        XCTAssertEqual(
            result,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: false, didExpire: false, wasBackgrounded: false))
        XCTAssertEqual(expiredCount, 0)

        // Also verify through AppModel when signed out and in offline demo mode.
        let model = AppModel(backgroundKeepAlive: keepAlive)
        XCTAssertFalse(model.hasActiveRooms)
        model.didEnterBackground()
        XCTAssertTrue(driver.begunNames.isEmpty)

        model.enterDemoMode()
        XCTAssertFalse(model.hasActiveRooms)
        model.didEnterBackground()
        XCTAssertTrue(driver.begunNames.isEmpty)
    }

    func testRefusedBackgroundTaskTreatsForegroundAsAfterSuspension() {
        driver.shouldGrant = false
        keepAlive.didEnterBackground(hasActiveRooms: true) {}

        XCTAssertEqual(driver.begunNames, [BackgroundKeepAlive.taskName])
        XCTAssertFalse(keepAlive.hasActiveTask)

        clock.advance(seconds: 5)
        let result = keepAlive.didBecomeActive()
        XCTAssertEqual(
            result,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: true, didExpire: false, wasBackgrounded: true))
        XCTAssertTrue(driver.endedTokens.isEmpty)
    }

    func testLongBackgroundWithoutExpirationTriggersSuspensionReconnect() {
        keepAlive.didEnterBackground(hasActiveRooms: true) {}
        clock.advance(seconds: 50)

        let result = keepAlive.didBecomeActive()
        XCTAssertEqual(
            result,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: true, didExpire: false, wasBackgrounded: true))
        XCTAssertEqual(driver.endedTokens, [BackgroundTaskToken(rawValue: 1)])
    }

    func testWallClockJumpTriggersSuspensionReconnect() {
        // Backward wall-clock jump > tolerance.
        keepAlive.didEnterBackground(hasActiveRooms: true) {}
        clock.advance(seconds: 5)
        clock.jumpWall(by: -60)

        let backward = keepAlive.didBecomeActive()
        XCTAssertEqual(
            backward,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: true, didExpire: false, wasBackgrounded: true))

        // Forward wall-clock jump past max keep-alive window.
        keepAlive.didEnterBackground(hasActiveRooms: true) {}
        clock.advance(seconds: 5)
        clock.jumpWall(by: 120)

        let forward = keepAlive.didBecomeActive()
        XCTAssertEqual(
            forward,
            BackgroundKeepAlive.ForegroundResult(afterSuspension: true, didExpire: false, wasBackgrounded: true))
    }

    func testDuplicateBackgroundTransitionDoesNotLeakTask() {
        keepAlive.didEnterBackground(hasActiveRooms: true) {}
        clock.advance(seconds: 5)
        keepAlive.didEnterBackground(hasActiveRooms: true) {}

        XCTAssertEqual(driver.begunNames.count, 1)
        let result = keepAlive.didBecomeActive()
        XCTAssertFalse(result.afterSuspension)
        XCTAssertEqual(driver.endedTokens, [BackgroundTaskToken(rawValue: 1)])
    }

    func testResetEndsActiveTaskAndIgnoresLateExpiration() {
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: true) { expiredCount += 1 }
        let token = BackgroundTaskToken(rawValue: 1)

        keepAlive.reset()
        XCTAssertFalse(keepAlive.hasActiveTask)
        XCTAssertEqual(driver.endedTokens, [token])

        driver.triggerExpiration(for: token)
        XCTAssertEqual(expiredCount, 0)
        XCTAssertEqual(driver.endedTokens, [token])
    }

    func testSynchronousExpirationInsideBeginEndsTokenWithoutLeak() {
        driver.expireSynchronouslyInBegin = true
        var expiredCount = 0
        keepAlive.didEnterBackground(hasActiveRooms: true) { expiredCount += 1 }

        XCTAssertEqual(expiredCount, 1)
        XCTAssertTrue(keepAlive.didExpire)
        XCTAssertFalse(keepAlive.hasActiveTask)
        XCTAssertEqual(driver.endedTokens, [BackgroundTaskToken(rawValue: 1)])

        let result = keepAlive.didBecomeActive()
        XCTAssertTrue(result.afterSuspension)
        XCTAssertTrue(result.didExpire)
        XCTAssertEqual(driver.endedTokens, [BackgroundTaskToken(rawValue: 1)])
    }

    // MARK: WorkspaceStore post-suspension presence grace

    func testWorkspaceStorePresenceGracePreventsTransientOfflineFlash() {
        var now: Int64 = 100_000
        let config = AppConfig(
            edgeURL: URL(string: "http://localhost:1")!, mode: .dev, userId: "u", orgId: "o",
            deviceId: "phone", deviceName: "Phone", devBearer: "dev")
        let store = WorkspaceStore(config: config)
        store.clockMs = { now }

        store.handle(.state(seq: 1, full: true, gcFloor: 0, rows: [], presence: ["mac": now]))
        store.handle(.connected)
        XCTAssertTrue(store.deviceOnline("mac"))
        XCTAssertFalse(store.deviceOnline("linux"))

        // Snapshot before suspension, then simulate a 2-minute suspension (past 30s TTL).
        store.snapshotOnlineDevicesForSuspension()
        now += 120_000
        XCTAssertFalse(store.deviceOnline("mac"), "without grace, stale presence is expired")

        // Post-suspension redial grants brief grace only to previously online devices.
        store.kickRoom(afterSuspension: true)
        now += 150
        XCTAssertTrue(store.deviceOnline("mac"), "fast post-suspension redial avoids transient offline flash")
        XCTAssertFalse(store.deviceOnline("linux"), "already-offline devices must stay offline")

        // Authoritative fresh state without `mac` clears grace and truthfully marks it offline.
        store.handle(.state(seq: 2, full: false, gcFloor: 0, rows: [], presence: [:]))
        XCTAssertFalse(store.deviceOnline("mac"))

        // Re-join with `mac` online, suspend again, and verify grace expires after 2s.
        store.handle(.state(seq: 3, full: false, gcFloor: 0, rows: [], presence: ["mac": now]))
        store.snapshotOnlineDevicesForSuspension()
        now += 120_000
        store.kickRoom(afterSuspension: true)
        now += WorkspaceStore.postSuspensionPresenceGraceMs - 1
        XCTAssertTrue(store.deviceOnline("mac"))
        now += 1
        XCTAssertFalse(store.deviceOnline("mac"), "grace window must expire when reconnect stalls")

        // Disconnect during grace clears it immediately.
        store.handle(.state(seq: 4, full: false, gcFloor: 0, rows: [], presence: ["mac": now]))
        store.snapshotOnlineDevicesForSuspension()
        now += 120_000
        store.kickRoom(afterSuspension: true)
        XCTAssertTrue(store.deviceOnline("mac"))
        store.handle(.disconnected)
        XCTAssertFalse(store.deviceOnline("mac"))
    }
}
