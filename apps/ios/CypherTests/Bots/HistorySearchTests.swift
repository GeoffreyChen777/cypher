// The workspace chat's history search on the phone (docs/design/
// workspace-segments.md §8.3): the host's reply decoded leniently, hits
// grouped by topic in best-hit order, match spans in UTF-16 units (as the
// engine sends them), and where a hit opens, a legacy range included.

import XCTest

@testable import Cypher

final class HistorySearchTests: XCTestCase {
    private func hit(_ segment: String, _ entry: String) -> TopicHit {
        TopicHit(
            segmentId: segment, chatId: Topics.doc(of: segment), entryId: entry, role: "user",
            excerpt: "merge when green", matches: [[0, 5]], score: -1)
    }

    func testTheReplyDecodesLeniently() throws {
        let reply = try JSONDecoder().decode(
            TopicSearchReply.self,
            from: Data(
                #"""
                {"hits":[{"segmentId":"c1","chatId":"c1","seq":1,"entryId":"m-3","at":5,"role":"assistant",
                  "excerpt":"x","matches":[[0,1]],"score":-1.5,"newField":true}],"unstored":1,"future":2}
                """#.utf8))
        XCTAssertEqual(reply.hits.first?.entryId, "m-3")
        XCTAssertEqual(reply.unstored, 1)
        XCTAssertEqual(reply.notIndexed, 0)
        XCTAssertEqual(try JSONDecoder().decode(TopicSearchReply.self, from: Data("{}".utf8)).hits, [])
    }

    func testHitsGroupByTopicBestFirst() {
        let rows = [
            BotSegment(id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, openedAt: 1, title: "Release prep"),
            BotSegment(id: "x0:3", botId: "b", chatId: "x0", seq: 3, state: .closed, openedAt: 1),
        ]
        let groups = TopicHitGroup.group(
            [hit("x0:3", "m-250"), hit("cur", "m-1"), hit("x0:3", "m-260"), hit("c1", "m-3")],
            segments: rows, currentChatId: "cur")
        XCTAssertEqual(groups.map(\.title), ["Topic 3", "This topic", "Release prep"])
        XCTAssertEqual(groups.map(\.hits.count), [2, 1, 1])
        XCTAssertNil(groups[1].when)
        XCTAssertNotNil(groups[0].when)
    }

    /// The CJK vector case: a character outside the BMP counts two units.
    func testMatchesCountUTF16Units() throws {
        let hit = TopicHit(
            segmentId: "c1", chatId: "c1", entryId: "m-3", excerpt: "好的，\u{2000B} merge 了", matches: [[6, 5]])
        XCTAssertEqual(hit.matchRanges.map { String(hit.excerpt[$0]) }, ["merge"])
        let bold = hit.highlighted.runs.filter { $0.inlinePresentationIntent == .stronglyEmphasized }
        XCTAssertEqual(bold.count, 1)
        // Out of range, empty and mid-surrogate spans are dropped.
        XCTAssertTrue(
            TopicHit(segmentId: "c", chatId: "c", entryId: "e", excerpt: "ab", matches: [[5, 2], [0, 0]]).matchRanges
                .isEmpty)
        XCTAssertTrue(
            TopicHit(segmentId: "c", chatId: "c", entryId: "e", excerpt: "\u{2000B}x", matches: [[1, 1]]).matchRanges
                .isEmpty)
    }

    func testAChoiceOpensTheTopicAtTheEntry() {
        var range = BotSegment(id: "x0:3", botId: "b", chatId: "x0", seq: 3, state: .closed, openedAt: 1)
        range.range = SegmentRange(from: "m-200", to: "m-311")
        let rows = [range, BotSegment(id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, openedAt: 1)]
        let here = TopicJump(hit: hit("cur", "m-1"), segments: rows, currentChatId: "cur")
        XCTAssertTrue(here.current)
        XCTAssertEqual(here.words, "merge")
        let old = TopicJump(hit: hit("x0:3", "m-250"), segments: rows, currentChatId: "cur")
        XCTAssertFalse(old.current)
        XCTAssertEqual(old.chatId, "x0")
        XCTAssertEqual(old.range, SegmentRange(from: "m-200", to: "m-311"))
        XCTAssertEqual(old.entryId, "m-250")
        XCTAssertEqual(BotPage.topic(old.segmentId, entryId: old.entryId), .topic("x0:3", entryId: "m-250"))
        XCTAssertEqual(BotPage(launchSpec: "board:topic:x0:3", botId: "b"), .topic("x0:3"))
        XCTAssertEqual(BotPage(launchSpec: "board:decisions", botId: "b"), .overview)
        XCTAssertEqual(BotPage(launchSpec: "board:decisions:c1", botId: "b"), .overview)
    }

    func testOfflineSearchFiltersTitlesAndSummaries() {
        var a = BotSegment(
            id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, openedAt: 1, title: "Release prep")
        a.summary = "Merged the PR when checks passed."
        let b = BotSegment(
            id: "c2", botId: "b", chatId: "c2", seq: 2, state: .closed, openedAt: 2, title: "Phone sends")
        XCTAssertEqual(TopicHitGroup.localMatches([a, b], botId: "b", query: "merged pr").map(\.id), ["c1"])
        XCTAssertEqual(TopicHitGroup.localMatches([a, b], botId: "b", query: "PHONE").map(\.id), ["c2"])
        XCTAssertTrue(TopicHitGroup.localMatches([a, b], botId: "b", query: "  ").isEmpty)
        XCTAssertTrue(TopicHitGroup.localMatches([a, b], botId: "z", query: "phone").isEmpty)
    }
}
