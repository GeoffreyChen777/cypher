import Security
import XCTest

@testable import Cypher

final class KeychainTests: XCTestCase {
    private let key = "keychain-tests-concurrent-save"

    override func tearDown() {
        Keychain.delete(key: key)
        super.tearDown()
    }

    /// Two writers of one key at once (the host app's token refresh and a
    /// sign-in; on a test run, the host app and a test's fixture): every save
    /// succeeds and the item holds one of the written values. With
    /// delete-then-add, one writer's add met the other's item and failed with
    /// `errSecDuplicateItem` (-25299), seen once in a local full run
    /// (2026-12-14).
    func testConcurrentSavesOfOneKeyAllSucceed() {
        Keychain.delete(key: key)
        let rounds = 50
        let writers = 8
        let statuses = OSStatusLog()
        for round in 0..<rounds {
            Keychain.delete(key: key)
            DispatchQueue.concurrentPerform(iterations: writers) { writer in
                statuses.append(Keychain.save("value-\(round)-\(writer)", key: key))
            }
            let stored = Keychain.load(key: key)
            XCTAssertTrue(
                stored?.hasPrefix("value-\(round)-") == true,
                "round \(round) kept \(stored ?? "nothing")")
        }
        let failures = statuses.values.filter { $0 != errSecSuccess }
        XCTAssertEqual(
            failures.count, 0,
            "saves that failed: \(failures.count) of \(rounds * writers), statuses \(Set(failures).sorted())")
    }

    /// A save replaces the value and its accessibility class in place.
    func testSaveReplacesAnExistingItem() {
        XCTAssertEqual(Keychain.save("first", key: key), errSecSuccess)
        XCTAssertEqual(Keychain.save("second", key: key, thisDeviceOnly: true), errSecSuccess)
        XCTAssertEqual(Keychain.load(key: key), "second")
    }
}

private final class OSStatusLog: @unchecked Sendable {
    private let lock = NSLock()
    private var statuses: [OSStatus] = []

    func append(_ status: OSStatus) { lock.withLock { statuses.append(status) } }
    var values: [OSStatus] { lock.withLock { statuses } }
}
