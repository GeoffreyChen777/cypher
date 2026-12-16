// E2ESyncPacer: when the phone reads `/trust/e2e`, given what the registry
// session and `GET /trust/chain` report (T2, docs/design/do-cost.md).

import XCTest
@testable import Cypher

final class E2ESyncPacerTests: XCTestCase {
    private let t0 = ContinuousClock.now

    private func at(_ seconds: Int) -> ContinuousClock.Instant { t0 + .seconds(seconds) }

    private func head(_ rev: UInt64) -> E2EHead {
        E2EHead(keys: 1, recoveryRev: 1, policyRev: 0, rev: rev)
    }

    /// A pacer that completed its initial sync at t0 with `rev == 3`.
    private func synced(rev: UInt64 = 3) -> E2ESyncPacer {
        var pacer = E2ESyncPacer(due: t0)
        pacer.synced(rev: rev, at: t0)
        return pacer
    }

    func testWithoutHeadsItReadsEveryFiveMinutes() {
        XCTAssertEqual(E2ESyncPacer.resync, .seconds(5 * 60))
        XCTAssertEqual(E2ESyncPacer.safety, .seconds(60 * 60))
        var pacer = synced()
        XCTAssertEqual(pacer.due, at(5 * 60))
        XCTAssertFalse(pacer.carried)
        // An older Worker: joined, never sends `trust.e2e`.
        pacer.joined(at: at(5))
        XCTAssertEqual(pacer.due, at(5 * 60))
        XCTAssertFalse(pacer.carried)
        pacer.synced(rev: 3, at: at(5 * 60))
        XCTAssertEqual(pacer.due, at(10 * 60))
    }

    func testAMatchingRegistryHeadDefersToTheOneHourSafetyPoll() {
        var pacer = synced(rev: 3)
        pacer.joined(at: at(1))
        pacer.registryHead(head(3), at: at(1))
        XCTAssertTrue(pacer.carried)
        XCTAssertEqual(pacer.due, at(60 * 60))
        pacer.synced(rev: 3, at: at(60 * 60))
        XCTAssertEqual(pacer.due, at(120 * 60), "safety cadence while heads are carried")
    }

    func testADifferentRegistryHeadWakesAtOnce() {
        var pacer = synced(rev: 3)
        pacer.registryHead(head(3), at: at(1))
        pacer.registryHead(head(4), at: at(10 * 60))
        XCTAssertEqual(pacer.due, at(10 * 60))
        XCTAssertTrue(pacer.carried)
    }

    func testDisconnectFallsBackToFiveMinutesUnlessRejoinMatches() {
        var pacer = synced(rev: 3)
        pacer.registryHead(head(3), at: at(1))
        pacer.left(at: at(10 * 60))
        XCTAssertFalse(pacer.carried)
        XCTAssertEqual(pacer.due, at(15 * 60))

        var rejoined = pacer
        rejoined.joined(at: at(10 * 60 + 5))
        rejoined.registryHead(head(3), at: at(10 * 60 + 5))
        XCTAssertTrue(rejoined.carried)
        XCTAssertEqual(rejoined.due, at(60 * 60), "unchanged reconnect skips GET /trust/e2e")

        var changed = pacer
        changed.joined(at: at(10 * 60 + 5))
        changed.registryHead(head(4), at: at(10 * 60 + 5))
        XCTAssertTrue(changed.carried)
        XCTAssertEqual(changed.due, at(10 * 60 + 5), "changed reconnect wakes immediately")

        var oldWorker = pacer
        oldWorker.joined(at: at(10 * 60 + 5))
        XCTAssertFalse(oldWorker.carried)
        XCTAssertEqual(oldWorker.due, at(15 * 60), "rejoin without e2e head keeps 5-minute fallback")
    }

    func testChainHeadDoesNotFlipCarriedWhenDisconnectedButWakesOnMismatch() {
        var pacer = synced(rev: 3)
        // Disconnected from registry: chain read piggybacks matching e2eHead.
        pacer.chainHead(head(3), at: at(60))
        XCTAssertFalse(pacer.carried, "chain-piggybacked head alone must not flip carried to true")
        XCTAssertEqual(pacer.due, at(5 * 60), "keeps 5-minute fallback while disconnected")

        // Chain read piggybacks a newer e2eHead: wakes immediately even while disconnected.
        pacer.chainHead(head(4), at: at(90))
        XCTAssertFalse(pacer.carried)
        XCTAssertEqual(pacer.due, at(90))
    }

    func testAHeadBeforeTheInitialSyncNeverDelaysStartup() {
        var pacer = E2ESyncPacer(due: t0)
        pacer.joined(at: t0)
        pacer.registryHead(head(0), at: t0)
        XCTAssertTrue(pacer.carried)
        XCTAssertEqual(pacer.due, t0, "startup sync must still run once")
        pacer.synced(rev: 0, at: at(1))
        XCTAssertEqual(pacer.due, at(1 + 60 * 60))
    }

    func testFailedSyncRetriesInFiveMinutesAndInFlightHeadChangeWakesImmediately() {
        var pacer = synced(rev: 3)
        pacer.registryHead(head(4), at: at(10))
        pacer.synced(rev: nil, at: at(10), ok: false)
        XCTAssertEqual(pacer.due, at(10 + 5 * 60))
        XCTAssertEqual(pacer.lastSyncedRev, 3)

        // While a fetch for rev 4 is in flight, rev 5 arrives on the registry.
        pacer.registryHead(head(5), at: at(20))
        pacer.synced(rev: 4, at: at(21), ok: true)
        XCTAssertEqual(pacer.due, at(21), "must not wait 60m when a newer rev was observed mid-sync")
        pacer.synced(rev: 5, at: at(22), ok: true)
        XCTAssertEqual(pacer.due, at(22 + 60 * 60))
    }
}
