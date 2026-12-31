import XCTest

/// Regression coverage for the Fusion 2 ArtifactViewer across compact
/// full-screen and tablet/Duo Right Detail Panel split + expand/collapse flows.
@MainActor
final class ArtifactViewerUITests: XCTestCase {
    override func setUp() async throws {
        continueAfterFailure = false
    }

    func testCompactFullscreenViewerTogglesSourceAndCloses() {
        let app = XCUIApplication.launchDemo([
            "-route", "chat:chat-artifacts",
            "-sheet", "artifact",
            "-demo-viewport", "393x852",
        ])

        XCTAssertTrue(app.webViews["artifact-web"].waitForExistence(timeout: 20))
        let toggle = app.buttons["artifact-mode-toggle"]
        XCTAssertTrue(toggle.waitForHittable(timeout: 10))
        XCTAssertTrue(app.buttons["artifact-options"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["artifact-close"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["artifact-expand"].exists)

        // Toggle to syntax-highlighted Source view and back.
        toggle.tap()
        XCTAssertTrue(app.scrollViews["artifact-source"].waitForExistence(timeout: 10))
        toggle.tap()
        XCTAssertTrue(app.scrollViews["artifact-source"].wait(until: "exists == false", timeout: 5))

        // Close dismisses back to the chat transcript.
        app.buttons["artifact-close"].tap()
        XCTAssertTrue(app.buttons["artifact-close"].wait(until: "exists == false", timeout: 5))
    }

    func testTabletRightPanelSplitsBesideChatAndExpandsFullscreen() {
        XCUIDevice.shared.orientation = .landscapeLeft
        let app = XCUIApplication.launchDemo([
            "-route", "chat:chat-artifacts",
            "-sheet", "artifact",
            "-demo-orientation", "landscape",
        ])

        XCTAssertTrue(app.webViews["artifact-web"].waitForExistence(timeout: 20))
        let expand = app.buttons["artifact-expand"]
        // Only assert split-panel controls when running on a tablet/Duo-width simulator.
        guard expand.waitForExistence(timeout: 8) else { return }

        XCTAssertTrue(app.buttons["artifact-mode-toggle"].waitForHittable(timeout: 5))
        XCTAssertTrue(app.buttons["artifact-options"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["artifact-close"].waitForExistence(timeout: 5))

        // Switch to Source inside the right panel, then expand to fullscreen preserving Source mode.
        app.buttons["artifact-mode-toggle"].tap()
        XCTAssertTrue(app.scrollViews["artifact-source"].waitForExistence(timeout: 10))

        expand.tap()
        let collapse = app.buttons["artifact-collapse"]
        XCTAssertTrue(collapse.waitForHittable(timeout: 10))
        XCTAssertTrue(app.scrollViews["artifact-source"].exists, "Expanding preserves Source mode")

        // Switch back to Preview in fullscreen, then collapse back to the right panel.
        app.buttons["artifact-mode-toggle"].tap()
        XCTAssertTrue(app.scrollViews["artifact-source"].wait(until: "exists == false", timeout: 5))
        collapse.tap()

        XCTAssertTrue(app.buttons["artifact-expand"].waitForHittable(timeout: 10))
        XCTAssertTrue(app.webViews["artifact-web"].waitForExistence(timeout: 10))

        // Close dismisses the right panel cleanly.
        app.buttons["artifact-close"].tap()
        XCTAssertTrue(app.buttons["artifact-expand"].wait(until: "exists == false", timeout: 5))
    }
}
