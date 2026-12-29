import UserNotifications
import XCTest
@testable import Cypher

/// CypherLaunch runs this test alone in a fresh process, with the regular
/// app entry point and offline launch arguments. No test-created model or view.
@MainActor
final class AppLaunchTests: XCTestCase {
    func testRestoresDemoChatInTheMainWindow() async throws {
        XCTAssertTrue(ProcessInfo.processInfo.arguments.contains("-demo"))
        let delegate = try XCTUnwrap(UNUserNotificationCenter.current().delegate as? PushAppDelegate)
        try await waitUntil("RootView to restore and HomeView to select the demo conversation") {
            delegate.controller?.currentChat == "chat-tabs"
        }
    }
}
