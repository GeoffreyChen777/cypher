import XCTest

/// Desktop-aligned model picker UI tests: floating provider icon rail,
/// favorites starring & view, cross-provider search, divider-free single-line
/// rows, Liquid Glass Thinking stepped slider, model option pills,
/// automatic tray hiding for reasoning-less models, and adaptive Sheet vs
/// Popover presentation across compact and tablet/Duo widths.
@MainActor
final class ModelPickerUITests: XCTestCase {
    override func tearDown() async throws {
        XCUIDevice.shared.orientation = .portrait
    }

    private func openModelPicker(
        appearance: String = "dark",
        orientation: UIDeviceOrientation = .portrait,
        extraArgs: [String] = []
    ) -> (app: XCUIApplication, chip: XCUIElement) {
        XCUIDevice.shared.orientation = orientation
        let app = XCUIApplication()
        app.launchArguments =
            ["-demo", "-reset-model-favorites", "-route", "chat:chat-tabs", "-appAppearance", appearance]
            + extraArgs
        app.launch()
        let editor = app.textViews
            .matching(NSPredicate(format: "identifier BEGINSWITH 'composer-editor-'")).firstMatch
        XCTAssertTrue(editor.waitForHittable(timeout: 20))
        editor.tap()

        let chip = app.buttons["model-chip"]
        XCTAssertTrue(chip.waitForHittable(timeout: 10))
        return (app, chip)
    }

    func testRailFavoritesSearchThinkingSliderAndOptions() {
        let (app, chip) = openModelPicker(appearance: "dark", orientation: .portrait)
        XCTAssertTrue(
            chip.label.contains("Pi demo model") && chip.label.contains("High"),
            "chip carries model and level: \(chip.label)")
        chip.tap()

        // Left floating provider icon rail + Favorites star + Thinking tray.
        let rail = app.otherElements["model-provider-rail"]
        XCTAssertTrue(rail.waitForExistence(timeout: 10))
        XCTAssertTrue(app.buttons["model-rail-favorites"].exists)
        XCTAssertTrue(app.otherElements["model-thinking-block"].exists)
        XCTAssertTrue(app.otherElements["thinking-levels"].exists)
        XCTAssertTrue(app.buttons["thinking-high"].isSelected, "opens on the chat's current level")
        // Lightweight sheet has no "Model" navigation bar.
        XCTAssertFalse(app.navigationBars["Model"].exists)
        capture(app, "dark-sheet-initial")

        // Switch to Claude via icon rail.
        app.buttons["model-provider-anthropic"].tap()
        let opus = app.buttons["model-row-anthropic/claude-opus-5-5"]
        XCTAssertTrue(opus.waitForHittable(timeout: 5))
        XCTAssertFalse(opus.isSelected)
        XCTAssertEqual(
            app.images.matching(identifier: "checkmark").count, 0,
            "no checkmark icon in model rows")
        XCTAssertFalse(
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS[c] '1M context'")).firstMatch.exists,
            "1M context subtitle removed")

        // Pick Opus -> Thinking slider (5 compact ticks) + Model options pills appear.
        opus.tap()
        XCTAssertTrue(app.otherElements["model-thinking-block"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["thinking-high"].isSelected)
        let xhigh = app.buttons["thinking-xhigh"]
        XCTAssertTrue(xhigh.waitForHittable(timeout: 5))
        xhigh.tap()
        XCTAssertTrue(xhigh.waitForSelected(timeout: 5))

        // Toggle model options (1M + Fast).
        XCTAssertTrue(app.otherElements["model-options-block"].waitForExistence(timeout: 5))
        let fastPill = app.buttons["model-option-speed"]
        let ctxPill = app.buttons["model-option-contextWindow"]
        XCTAssertTrue(fastPill.waitForHittable(timeout: 5))
        XCTAssertTrue(ctxPill.waitForHittable(timeout: 5))
        fastPill.tap()
        XCTAssertTrue(fastPill.waitForSelected(timeout: 5))
        ctxPill.tap()
        XCTAssertTrue(ctxPill.waitForSelected(timeout: 5))
        capture(app, "dark-sheet-opus-options")

        // Star Opus without changing selection, then verify Favorites rail view.
        let starOpus = app.buttons["model-star-anthropic/claude-opus-5-5"]
        XCTAssertTrue(starOpus.waitForHittable(timeout: 5))
        starOpus.tap()
        XCTAssertTrue(starOpus.waitForSelected(timeout: 5))

        app.buttons["model-rail-favorites"].tap()
        XCTAssertTrue(app.buttons["model-row-anthropic/claude-opus-5-5"].waitForHittable(timeout: 5))
        capture(app, "dark-sheet-favorites")

        // Cross-provider search hides the left rail and surfaces matches across providers.
        let searchField = app.textFields["model-search-field"]
        XCTAssertTrue(searchField.waitForHittable(timeout: 5))
        searchField.tap()
        searchField.typeText("Sol")
        XCTAssertTrue(app.buttons["model-row-openai-codex/gpt-6.1-sol"].waitForHittable(timeout: 5))
        XCTAssertFalse(rail.exists, "left rail hides while searching")
        capture(app, "dark-sheet-search")

        // Clear search -> rail returns.
        let clearSearch = app.buttons["model-search-clear"]
        XCTAssertTrue(clearSearch.waitForHittable(timeout: 5))
        clearSearch.tap()
        XCTAssertTrue(rail.waitForExistence(timeout: 5))

        // Pick Haiku (no reasoning levels, no options) -> both trays hide completely.
        app.buttons["model-provider-anthropic"].tap()
        let haiku = app.buttons["model-row-anthropic/claude-haiku-4-5"]
        XCTAssertTrue(haiku.waitForHittable(timeout: 5))
        haiku.tap()
        XCTAssertTrue(
            app.otherElements["model-thinking-block"].wait(until: "exists == false", timeout: 5),
            "thinking tray hides when model has no reasoning levels")
        XCTAssertFalse(app.otherElements["model-options-block"].exists)
        XCTAssertFalse(app.staticTexts["Claude Haiku 4.5 doesn't take a thinking level."].exists)
        capture(app, "dark-sheet-haiku-no-thinking")

        // Switch back to Opus, set X-High and Fast, close, and verify ModelChip suffix.
        opus.tap()
        XCTAssertTrue(app.buttons["thinking-high"].waitForExistence(timeout: 5))
        xhigh.tap()
        XCTAssertTrue(xhigh.waitForSelected(timeout: 5))
        fastPill.tap()
        XCTAssertTrue(fastPill.waitForSelected(timeout: 5))

        let closeBtn = app.buttons["model-picker-close"]
        if closeBtn.exists && closeBtn.isHittable {
            closeBtn.tap()
        } else {
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.15, dy: 0.15)).tap()
        }
        XCTAssertTrue(chip.waitForHittable(timeout: 15))
        XCTAssertTrue(
            chip.label.contains("Claude Opus 5.5") && chip.label.contains("X-High") && chip.label.contains("Fast"),
            "chip shows model, reasoning and active option: \(chip.label)")
        capture(app, "dark-chip-updated")
    }

    func testLightSheetShowsDesktopAlignedChrome() {
        let (app, chip) = openModelPicker(appearance: "light", orientation: .portrait)
        chip.tap()
        XCTAssertTrue(app.otherElements["model-provider-rail"].waitForExistence(timeout: 10))
        app.buttons["model-provider-anthropic"].tap()
        let opus = app.buttons["model-row-anthropic/claude-opus-5-5"]
        XCTAssertTrue(opus.waitForHittable(timeout: 5))
        opus.tap()
        XCTAssertTrue(app.otherElements["model-options-block"].waitForExistence(timeout: 5))
        app.buttons["model-option-speed"].tap()
        XCTAssertTrue(app.buttons["model-option-speed"].waitForSelected(timeout: 5))
        capture(app, "light-sheet-opus-options")
    }

    func testTabletShellPresentsAnchoredPopoverInDarkAndLight() {
        for appearance in ["dark", "light"] {
            XCUIDevice.shared.orientation = .landscapeLeft
            let app = XCUIApplication()
            app.launchArguments = [
                "-demo", "-reset-model-favorites", "-route", "chat:chat-tabs",
                "-appAppearance", appearance, "-demo-orientation", "landscape",
            ]
            app.launch()
            XCTAssertTrue(
                app.otherElements["tablet-canvas-header"].waitForExistence(timeout: 20),
                "\(appearance): landscape iPhone Duo enters tablet shell")
            let editor = app.textViews
                .matching(NSPredicate(format: "identifier BEGINSWITH 'composer-editor-'")).firstMatch
            XCTAssertTrue(editor.waitForHittable(timeout: 15))
            editor.tap()
            let chip = app.buttons["model-chip"]
            if !chip.waitForHittable(timeout: 6) {
                editor.tap()
            }
            XCTAssertTrue(chip.waitForHittable(timeout: 10), "\(appearance): model chip appears")
            let chipFrame = chip.frame
            chip.tap()

            let rail = app.otherElements["model-provider-rail"]
            XCTAssertTrue(rail.waitForExistence(timeout: 10), "\(appearance): rail opens in popover")
            // Popover omits the sheet-only close button and keeps desktop ~360pt width
            // rather than degrading into a full-width sheet.
            XCTAssertFalse(
                app.buttons["model-picker-close"].exists,
                "\(appearance): tablet/Duo shell must present Popover, not Sheet")
            let thinking = app.otherElements["model-thinking-block"]
            XCTAssertTrue(thinking.waitForExistence(timeout: 5))
            XCTAssertLessThan(
                thinking.frame.width, 400,
                "\(appearance): popover stays near desktop 360pt width (got \(thinking.frame.width))")
            XCTAssertLessThanOrEqual(
                thinking.frame.maxY, chipFrame.maxY + 4,
                "\(appearance): popover anchors above ModelChip")

            app.buttons["model-provider-anthropic"].tap()
            let opus = app.buttons["model-row-anthropic/claude-opus-5-5"]
            XCTAssertTrue(opus.waitForHittable(timeout: 5))
            opus.tap()
            XCTAssertTrue(app.otherElements["model-options-block"].waitForExistence(timeout: 5))
            app.buttons["model-option-speed"].tap()
            XCTAssertTrue(app.buttons["model-option-speed"].waitForSelected(timeout: 5))
            capture(app, "\(appearance)-popover-opus-options")
        }
    }
}
