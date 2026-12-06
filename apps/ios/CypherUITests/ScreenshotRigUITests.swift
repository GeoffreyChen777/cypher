import XCTest

/// Development screenshot rig, skipped unless asked for: writes a PNG of each
/// demo screen named in `CYPHER_SHOTS` to `CYPHER_SHOT_DIR` (both passed to
/// the test runner as `TEST_RUNNER_CYPHER_SHOTS` / `TEST_RUNNER_CYPHER_SHOT_DIR`).
///
/// `CYPHER_SHOTS` is `name=arguments` entries separated by `;`, the arguments
/// space-separated launch arguments after `-demo`, e.g.
/// `home=;dark-chat=-route chat:chat-veil -appAppearance dark`. Words
/// starting with `@` are gestures run in order once the screen has settled,
/// not launch arguments: `@swipeUp`, `@swipeDown`, `@tap:<identifier>`,
/// `@press:<identifier>` (a long press: opens the element's context menu,
/// which a held `@drag` in place does not), `@wait`, and
/// `@drag:<x1>,<y1>,<x2>,<y2>,<hold>` — a touch held `hold` seconds at the
/// first point, then dragged to the second, in points from the screen's top
/// left: a hold of 1 selects text from there, 0.1 scrolls.
///
/// For a live app, `CYPHER_SHOT_BUNDLE` (`TEST_RUNNER_CYPHER_SHOT_BUNDLE`) names an
/// installed bundle to drive instead of the demo build (e.g. the CypherDev bundle
/// on a local Edge; no `-demo`; `CYPHER_DEV_EDGE_URL` is passed on to it), and more
/// gestures help: `@tapText:<label part>`
/// and `@tapValue:<value part>` (`_` for spaces), `@type:<text>` (`_` for
/// spaces) into the focused field, `@sleep:<seconds>`, `@shot:<name>` (a PNG
/// mid-sequence) and `@dump:<name>` (the element tree as text).
///
/// `CYPHER_SHOT_ATTACH` (`TEST_RUNNER_CYPHER_SHOT_ATTACH`, any value) drives
/// the app as someone else runs it instead of launching it: the rig waits (ten
/// minutes at most) until the app is in the foreground, so start it with
/// `simctl launch <udid> <bundle> -demo …` once this test case has started
/// (`xcodebuild test` installs the app first, which stops a running one), and
/// stop it yourself. For a loaded machine, where XCUITest's own launch times
/// out ("does not have a process ID") although `simctl launch` takes seconds.
/// An entry's launch arguments are then ignored; its gestures run as usual.
final class ScreenshotRigUITests: XCTestCase {
    @MainActor
    func testWritesTheRequestedScreens() throws {
        let env = ProcessInfo.processInfo.environment
        guard let shots = env["CYPHER_SHOTS"], let dir = env["CYPHER_SHOT_DIR"] else {
            throw XCTSkip("Screenshot rig: set CYPHER_SHOTS and CYPHER_SHOT_DIR to use it.")
        }
        let settle = Double(env["CYPHER_SHOT_SETTLE"] ?? "") ?? 2.5
        for entry in shots.split(separator: ";") {
            let parts = entry.split(separator: "=", maxSplits: 1).map(String.init)
            guard let name = parts.first, !name.isEmpty else { continue }
            let words = (parts.count > 1 ? parts[1] : "").split(separator: " ").map(String.init)
            // CYPHER_SHOT_BUNDLE drives an installed app (e.g. the live Dev
            // bundle) instead of the demo build under test.
            let bundle = env["CYPHER_SHOT_BUNDLE"]
            let app = bundle.map { XCUIApplication(bundleIdentifier: $0) } ?? XCUIApplication()
            app.launchArguments = (bundle == nil ? ["-demo"] : []) + words.filter { !$0.hasPrefix("@") }
            // The Dev bundle reads its Edge from its own environment only; pass the
            // runner's (`TEST_RUNNER_CYPHER_DEV_EDGE_URL`) on, for an Edge on another port.
            if bundle != nil, let edge = env["CYPHER_DEV_EDGE_URL"] {
                app.launchEnvironment["CYPHER_DEV_EDGE_URL"] = edge
            }
            let attach = env["CYPHER_SHOT_ATTACH"] != nil
            if attach {
                _ = app.wait(for: .runningForeground, timeout: 600)
                app.activate()
            } else {
                app.launch()
            }
            Thread.sleep(forTimeInterval: settle)
            for gesture in words where gesture.hasPrefix("@") {
                switch gesture {
                case "@swipeUp": app.swipeUp()
                case "@swipeDown": app.swipeDown()
                case "@wait": Thread.sleep(forTimeInterval: settle)
                default:
                    if gesture.hasPrefix("@tap:") {
                        let element = app.descendants(matching: .any)[String(gesture.dropFirst(5))].firstMatch
                        if element.waitForExistence(timeout: 5) { element.tap() }
                    } else if gesture.hasPrefix("@press:") {
                        let element = app.descendants(matching: .any)[String(gesture.dropFirst(7))].firstMatch
                        if element.waitForExistence(timeout: 5) { element.press(forDuration: 1.2) }
                    } else if gesture.hasPrefix("@type:") {
                        app.typeText(String(gesture.dropFirst(6)).replacingOccurrences(of: "_", with: " "))
                    } else if gesture.hasPrefix("@sleep:") {
                        Thread.sleep(forTimeInterval: Double(gesture.dropFirst(7)) ?? 1)
                    } else if gesture.hasPrefix("@dump:") {
                        let file = URL(fileURLWithPath: dir).appendingPathComponent("\(gesture.dropFirst(6)).txt")
                        try app.debugDescription.write(to: file, atomically: true, encoding: .utf8)
                    } else if gesture.hasPrefix("@tapText:") {
                        let label = String(gesture.dropFirst(9)).replacingOccurrences(of: "_", with: " ")
                        let element = app.descendants(matching: .any).matching(
                            NSPredicate(format: "label CONTAINS %@", label)
                        ).firstMatch
                        if element.waitForExistence(timeout: 5) { element.tap() }
                    } else if gesture.hasPrefix("@tapValue:") {
                        let value = String(gesture.dropFirst(10)).replacingOccurrences(of: "_", with: " ")
                        let element = app.buttons.matching(NSPredicate(format: "value CONTAINS %@", value)).firstMatch
                        if element.waitForExistence(timeout: 5) { element.tap() }
                    } else if gesture.hasPrefix("@shot:") {
                        let shot = URL(fileURLWithPath: dir).appendingPathComponent("\(gesture.dropFirst(6)).png")
                        try XCUIScreen.main.screenshot().pngRepresentation.write(to: shot)
                    } else if gesture.hasPrefix("@drag:") {
                        let v = gesture.dropFirst(6).split(separator: ",").compactMap { Double($0) }
                        guard v.count == 5 else { continue }
                        let origin = app.coordinate(withNormalizedOffset: .zero)
                        origin.withOffset(CGVector(dx: v[0], dy: v[1])).press(
                            forDuration: v[4], thenDragTo: origin.withOffset(CGVector(dx: v[2], dy: v[3])),
                            withVelocity: v[4] < 0.5 ? .fast : 150, thenHoldForDuration: 0.6)
                    }
                }
                Thread.sleep(forTimeInterval: 1)
            }
            let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name).png")
            try XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
            if !attach { app.terminate() }
        }
    }
}
