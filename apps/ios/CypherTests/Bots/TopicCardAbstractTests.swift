// A topic card's abstract on the card's own width (docs/design/workspace-
// segments.md §8.2): the shared rule is handed the columns the card really
// has, its text is checked against the text as drawn, and SwiftUI's line
// limit — the net under it — is left with nothing to cut. The regression
// this pins: an iPhone handed a wide card's 92 columns clamped
// "…旧卡片把摘要压成三行，经…" mid-word, where the desktop ended on a sentence.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class TopicCardAbstractTests: XCTestCase {
    /// The card the owner saw (workspace-topics-v1.json carries the same
    /// summary on a wide card and on a phone's).
    private let seen =
        "你决定把折叠的话题卡片改成安静的一版：一行日期和标题，两行摘要，再往下是你自己说过的决定。"
        + "旧卡片把摘要压成三行，经常在半个词上截断，比如把“有两个 i”切开，中文里这件事更明显。"
        + "我们先把四条规则写进 proto，再让桌面端和 iOS 端都按它们渲染，向量文件同时为两端作证。"
        + "大小、时间和消息条数都移到展开后的那一行，因为它们是事后取证用的，决定才是会留下来的东西。"
    private let firstSentence = "你决定把折叠的话题卡片改成安静的一版：一行日期和标题，两行摘要，再往下是你自己说过的决定。"

    /// What a card leaves its abstract: the screen less the lead's 16 pt
    /// margins and the card's 12 pt insets (TopicLeadView, TopicCardView).
    private func textWidth(screen: CGFloat) -> CGFloat { screen - 2 * 16 - 2 * 12 }

    /// The abstract's text size at a Dynamic Type setting, as the card's
    /// `@ScaledMetric(relativeTo: .footnote)` reads it.
    private func fontPx(_ size: DynamicTypeSize) -> CGFloat {
        UIFontMetrics(forTextStyle: .footnote).scaledValue(
            for: TopicAbstractLayout.fontPoints,
            compatibleWith: UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(size)))
    }

    /// The card's own fit, as `TopicCardView` does it.
    private func fitted(_ summary: String?, width: CGFloat, size: DynamicTypeSize = .large) -> (text: String, cut: Bool)
    {
        let px = fontPx(size)
        let cols = TopicLimits.abstractCols(width: Double(width), fontPx: Double(px))
        return topicFittedAbstract(summary, lines: TopicLimits.abstractLines, cols: cols) {
            TopicAbstractLayout.lines($0, width: width, fontPx: px) <= TopicLimits.abstractLines
        }
    }

    /// The height SwiftUI gives the card's own text view in `width`.
    private func height(_ text: String, lines: Int?, width: CGFloat, size: DynamicTypeSize) -> CGFloat {
        let host = UIHostingController(
            rootView: TopicAbstractText(text: text, lines: lines)
                .frame(width: width, alignment: .leading)
                .environment(\.dynamicTypeSize, size))
        return host.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
    }

    /// SwiftUI's line limit would cut `text` on a card this wide.
    private func clamped(_ text: String, width: CGFloat, size: DynamicTypeSize = .large) -> Bool {
        height(text, lines: nil, width: width, size: size)
            > height(text, lines: TopicLimits.abstractLines, width: width, size: size) + 0.5
    }

    private func summaries() throws -> [String] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/workspace-topics-v1.json")
        let vector = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(vector["summaryAbstract"] as? [[String: Any]])
        var seenOnce = Set<String>()
        return cases.compactMap { $0["summary"] as? String }
            .filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
            .filter { seenOnce.insert($0).inserted }
    }

    /// The named regression: on an iPhone in portrait the card the owner
    /// saw ends on its first whole sentence, as the desktop's does on its
    /// second — and the line limit has nothing left to cut.
    func testAnIPhoneCardEndsOnASentenceNotMidWord() {
        for screen in [393, 402, 440] as [CGFloat] {
            let width = textWidth(screen: screen)
            let cols = TopicLimits.abstractCols(width: Double(width), fontPx: Double(fontPx(.large)))
            XCTAssertLessThan(cols, 62, "\(screen): a phone's card holds far fewer columns than a wide one's 92")
            let got = fitted(seen, width: width)
            XCTAssertEqual(got.text, firstSentence, "\(screen) pt, \(cols) columns")
            XCTAssertTrue(got.cut)
            XCTAssertFalse(clamped(got.text, width: width), "\(screen): the rule ended it, not the line limit")
        }
        XCTAssertEqual(TopicLimits.abstractCols(width: Double(textWidth(screen: 393)), fontPx: 13), 51)
        // What the phone drew before: a wide card's columns, which the line
        // limit then cut a second time (this is the check that the check
        // above can fail).
        let wide = topicSummaryAbstract(seen, lines: 2, cols: TopicLimits.abstractCols).text
        XCTAssertTrue(wide.hasSuffix("中文里这件事更明显。"))
        XCTAssertTrue(clamped(wide, width: textWidth(screen: 393)))
    }

    /// Every summary of the shared table, on a phone, a phone on its side,
    /// an iPad and at larger text: what the card draws fits its two lines
    /// as SwiftUI lays it out, and it is always a text the rule ended — at
    /// a sentence's own mark or with one '…' — never one the limit cut.
    func testWhatTheCardDrawsFitsItsLinesAtEveryWidthAndTextSize() throws {
        let sizes: [DynamicTypeSize] = [.large, .xxxLarge, .accessibility2]
        let screens: [CGFloat] = [393, 440, 874, 1032]
        for summary in try summaries() {
            for screen in screens {
                for size in sizes {
                    let width = textWidth(screen: screen)
                    let got = fitted(summary, width: width, size: size)
                    let name = "\(screen) pt at \(size): \(got.text)"
                    XCTAssertFalse(got.text.isEmpty, name)
                    XCTAssertFalse(clamped(got.text, width: width, size: size), name)
                    XCTAssertLessThanOrEqual(
                        TopicAbstractLayout.lines(got.text, width: width, fontPx: fontPx(size)),
                        TopicLimits.abstractLines, name)
                    let whole = topicSummaryAbstract(summary, lines: 1, cols: .max).text
                    if got.cut {
                        XCTAssertTrue(topicAbstractEndsSentence(got.text), name)
                        let ellipsis = got.text.hasSuffix("…") && !whole.hasPrefix(got.text)
                        let kept = ellipsis ? String(got.text.dropLast()) : got.text
                        XCTAssertTrue(whole.hasPrefix(kept), name)
                        // Never inside a Latin word: a letter is not cut
                        // from the letter after it.
                        if let next = whole.dropFirst(kept.count).unicodeScalars.first,
                            let last = kept.unicodeScalars.last, next.isASCII, last.isASCII
                        {
                            XCTAssertFalse(next.properties.isAlphabetic && last.properties.isAlphabetic, name)
                        }
                    } else {
                        XCTAssertEqual(got.text, whole, name)
                    }
                }
            }
        }
    }

    /// Larger text holds fewer columns on the same card: the size the
    /// columns are worked out from is the scaled one.
    func testLargerTextHoldsFewerColumns() {
        let width = textWidth(screen: 393)
        XCTAssertEqual(fontPx(.large), 13, accuracy: 0.01)
        XCTAssertGreaterThan(fontPx(.accessibility2), fontPx(.xxxLarge))
        XCTAssertGreaterThan(fontPx(.xxxLarge), fontPx(.large))
        let cols = [DynamicTypeSize.large, .xxxLarge, .accessibility2].map {
            TopicLimits.abstractCols(width: Double(width), fontPx: Double(fontPx($0)))
        }
        XCTAssertEqual(cols, cols.sorted(by: >))
        XCTAssertGreaterThan(cols[0], cols[2])
    }

    /// When the drawing says the rule's text needs a line too many, the
    /// rule is asked again on fewer columns — the text never comes from
    /// anywhere else — and a text that fits is taken as it is.
    func testTheFitAsksTheRuleAgainOnFewerColumns() throws {
        // Fits as estimated: the rule's own answer, asked once.
        var asked = 0
        let first = topicFittedAbstract(seen, lines: 2, cols: 51) { _ in
            asked += 1
            return true
        }
        XCTAssertEqual(first.text, firstSentence)
        XCTAssertEqual(asked, 1)
        // The drawing holds less than the estimate: no whole sentence is
        // left, so the rule cuts at its budget, with its own '…'.
        var measured: [String] = []
        let short = topicFittedAbstract(seen, lines: 2, cols: 51) { text in
            measured.append(text)
            return text.unicodeScalars.count <= 40
        }
        XCTAssertTrue(short.cut)
        XCTAssertTrue(short.text.hasSuffix("…"))
        XCTAssertLessThanOrEqual(short.text.unicodeScalars.count, 40)
        XCTAssertTrue(seen.hasPrefix(String(short.text.dropLast())))
        XCTAssertEqual(measured.first, firstSentence)
        XCTAssertEqual(Set(measured).count, measured.count, "only a text that changed is measured again")
        // The rule's own text, on the widest columns whose text fits.
        let landed = (1...51).reversed().first {
            topicSummaryAbstract(seen, lines: 2, cols: $0).text.unicodeScalars.count <= 40
        }
        XCTAssertEqual(
            short.text, topicSummaryAbstract(seen, lines: 2, cols: try XCTUnwrap(landed)).text,
            "the rule's own text, on the widest columns that fit")
        // English steps back a word at a time, never into one.
        let english =
            "We moved the permission rules, the topic close pass, the decision rows and the memory reclaim into one "
            + "table-driven description that both clients read"
        let narrow = topicFittedAbstract(english, lines: 2, cols: 46) { $0.count <= 60 }
        XCTAssertEqual(narrow.text, "We moved the permission rules, the topic close pass, the…")
        // Nothing the rule can make fits: the estimate's text, under the net.
        let none = topicFittedAbstract(seen, lines: 2, cols: 51) { _ in false }
        XCTAssertEqual(none.text, firstSentence)
        // No summary, no columns: nothing to fit.
        XCTAssertEqual(topicFittedAbstract(nil, lines: 2, cols: 51) { _ in false }.text, "")
        XCTAssertEqual(topicFittedAbstract(seen, lines: 2, cols: 0) { _ in true }.text, "")
    }

    /// The card keeps its last fit while nothing it depends on changed.
    func testTheFitIsKeptWhileWidthSizeAndSummaryStay() {
        let memo = TopicAbstractMemo()
        var made = 0
        func text(_ width: CGFloat, _ summary: String? = "s") -> String {
            memo.text(.init(summary: summary, width: width, fontPx: 13)) {
                made += 1
                return "\(width)"
            }
        }
        XCTAssertEqual(text(337), "337.0")
        XCTAssertEqual(text(337), "337.0")
        XCTAssertEqual(made, 1)
        XCTAssertEqual(text(764), "764.0")
        XCTAssertEqual(text(764, "other"), "764.0")
        XCTAssertEqual(made, 3)
    }

    /// A resting card counts its decisions on one faint line; the open card
    /// lists every one of them with the owner's words.
    func testTheOpenCardListsEveryDecision() throws {
        let row = BotSegment(id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, reason: .idle, openedAt: 1)
        let decisions = try (1...5).map { n in
            try JSONDecoder().decode(
                TopicDecision.self,
                from: Data(
                    #"{"id":"d\#(n)","botId":"b","at":\#(n),"recordedAt":\#(n),"text":"t\#(n)","words":"w\#(n)","segmentId":"c1","chatId":"c1"}"#
                        .utf8))
        }
        let card = TopicCardModel(row, decisions: decisions)
        XCTAssertEqual(card.countLine, "5 decisions · open to read")
        XCTAssertEqual(card.decisionRows.map(\.id), ["d1", "d2", "d3", "d4", "d5"])
        XCTAssertEqual(card.decisionRows.map(\.words), ["w1", "w2", "w3", "w4", "w5"])
        XCTAssertNil(TopicCardModel(row, decisions: []).countLine)
    }
}
