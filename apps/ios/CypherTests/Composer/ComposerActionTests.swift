// The composer's action button names what it does (docs/design/runtimes.md
// §15.12, phase 3's live run: Stop, a bare square, had no accessibility label
// and the arrow read only "Up Arrow"): VoiceOver reads Send, Steer or Stop,
// and the UI tests find it by `composer-send` / `composer-steer` /
// `composer-stop`.

import XCTest

@testable import Cypher

final class ComposerActionTests: XCTestCase {
    func testTheButtonIsNamedForWhatATapDoes() {
        let cases: [(showStop: Bool, hasContent: Bool, action: ComposerAction, label: String, id: String)] = [
            (false, false, .send, "Send", "composer-send"),
            (false, true, .send, "Send", "composer-send"),
            (true, true, .steer, "Steer", "composer-steer"),
            (true, false, .stop, "Stop", "composer-stop"),
        ]
        for (showStop, hasContent, action, label, id) in cases {
            let got = ComposerAction(showStop: showStop, hasContent: hasContent)
            XCTAssertEqual(got, action, "showStop \(showStop), content \(hasContent)")
            XCTAssertEqual(got.accessibilityLabel, label)
            XCTAssertEqual(got.accessibilityIdentifier, id)
        }
    }
}
