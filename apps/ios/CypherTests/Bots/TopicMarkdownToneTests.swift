// The topic card's opened summary is markdown in the card's own tone: the
// card's 13 pt and one quiet neutral ink. Every other markdown surface keeps
// the transcript's metrics and inks (the environment's default).

import SwiftUI
import UIKit
import XCTest

@testable import Cypher

@MainActor
final class TopicMarkdownToneTests: XCTestCase {
    func testTheDefaultToneIsTheTranscripts() {
        let tone = MarkdownTone.transcript
        XCTAssertEqual(tone, MarkdownTone())
        XCTAssertEqual(tone.textSize, MD.textSize)
        XCTAssertEqual(tone.lineHeight, MD.lineHeight)
        XCTAssertEqual(tone.codeTextSize, MD.codeTextSize)
        XCTAssertEqual(tone.blockGap, MD.blockGap)
        XCTAssertFalse(tone.muted)
        for level in 1...4 {
            XCTAssertEqual(tone.heading(level).size, MD.headingMetrics(level).size)
            XCTAssertEqual(tone.heading(level).line, MD.headingMetrics(level).line)
        }
        // The ink is left exactly as the transcript's styling made it.
        let text = TranscriptTextStyle.inline([InlineRun(text: "plain", style: InlineStyle())])
        XCTAssertTrue(tone.ink(text) === text)
        XCTAssertEqual(
            EnvironmentValues().markdownTone, .transcript, "surfaces that set nothing read as before")
    }

    func testTheCardsToneIsThirteenPointsAndMuted() {
        let tone = MarkdownTone.card(size: TopicAbstractLayout.fontPoints)
        XCTAssertEqual(tone.textSize, 13, "the card's abstract and decisions are 13 pt")
        XCTAssertEqual(tone.lineHeight, 19)
        XCTAssertEqual(tone.codeTextSize, 12)
        XCTAssertEqual(tone.blockGap, 6)
        XCTAssertTrue(tone.muted)
        // Headings scale with the body: an h3 is 15/22 beside 14/22.
        XCTAssertEqual(tone.heading(3).size, 15 * 13 / 14, accuracy: 0.001)
        // Markers are faint and neutral, never the accent.
        XCTAssertEqual(tone.markerColor, Theme.textFaint)
        XCTAssertNotEqual(MarkdownTone.transcript.markerColor, Theme.textFaint)
    }

    func testMutedInkIsOneNeutralInkForEveryRun() {
        let runs = [
            InlineRun(text: "Plain ", style: InlineStyle()),
            InlineRun(text: "bold ", style: InlineStyle(bold: true)),
            InlineRun(text: "link ", style: InlineStyle(link: "https://example.com")),
            InlineRun(text: "code", style: InlineStyle(code: true)),
        ]
        let tone = MarkdownTone.card(size: 13)
        let plain = TranscriptTextStyle.inline(runs, size: tone.textSize, lineHeight: tone.lineHeight)
        let muted = tone.ink(plain)
        XCTAssertEqual(muted.string, plain.string, "colours only, never the text")
        let expected = UIColor(Theme.textMuted)
        var ranges = 0
        muted.enumerateAttribute(.foregroundColor, in: NSRange(location: 0, length: muted.length)) {
            value, _, _ in
            ranges += 1
            XCTAssertEqual(value as? UIColor, expected)
        }
        XCTAssertEqual(ranges, 1, "one ink across the paragraph")
        // Fonts, links and inline-code boxes stay where they were.
        for key in [NSAttributedString.Key.font, .link, .cypherInlineCode, .paragraphStyle] {
            var before: [String] = []
            var after: [String] = []
            plain.enumerateAttribute(key, in: NSRange(location: 0, length: plain.length)) { v, r, _ in
                before.append("\(r) \(String(describing: v))")
            }
            muted.enumerateAttribute(key, in: NSRange(location: 0, length: muted.length)) { v, r, _ in
                after.append("\(r) \(String(describing: v))")
            }
            XCTAssertEqual(before, after, "\(key.rawValue) unchanged")
        }
        // Fenced code: the same, with no syntax colour.
        let code = tone.ink(TranscriptTextStyle.code("let x = 1", spans: [], size: tone.codeTextSize))
        code.enumerateAttribute(.foregroundColor, in: NSRange(location: 0, length: code.length)) { value, _, _ in
            XCTAssertEqual(value as? UIColor, expected)
        }
    }
}
