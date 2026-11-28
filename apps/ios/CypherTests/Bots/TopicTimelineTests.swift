// The workspace chat's timeline on the phone (docs/design/workspace-
// segments.md §8): the cards and dividers above the current topic, what
// they say, a legacy range's entries, the pull-once doc cache's LRU, and
// the composer's draft riding over a rollover.

import XCTest

@testable import Cypher

@MainActor
final class TopicTimelineTests: XCTestCase {
    private let utc = TimeZone(identifier: "UTC")!

    private func segment(
        _ id: String, _ seq: Int, _ state: SegmentState, reason: SegmentReason = .idle, opened: Int64 = 0
    ) -> BotSegment {
        BotSegment(
            id: id, botId: "b", chatId: String(id.split(separator: ":").first ?? Substring(id)), seq: seq,
            state: state, reason: reason, openedAt: opened)
    }

    func testTheLeadIsTheEarlierTopicsOldestFirst() {
        var first = segment("c1", 1, .closed, reason: .first, opened: 1_764_230_400_000)
        first.lastAt = 1_764_230_400_000 + 3_600_000
        let second = segment("c2", 2, .open, opened: 1_764_230_400_000 + 8 * 3_600_000)
        let lead = Topics.lead(botId: "b", chatId: "c2", segments: [second, first], decisions: [], zone: utc)
        XCTAssertEqual(lead.map(\.id), ["card-c1", "divider-c2"])
        guard case .divider(let divider) = lead[1] else { return XCTFail("no divider") }
        XCTAssertEqual(divider.label, "New topic · Thu 27 Nov, 16:00")
        XCTAssertEqual(divider.reason, "after 7 h quiet")
        XCTAssertEqual(divider.digestChatId, "c2")
        // No earlier topics: nothing leads (the current topic alone).
        XCTAssertTrue(Topics.lead(botId: "b", chatId: "c2", segments: [second], decisions: []).isEmpty)
    }

    func testTheLastDividerFollowsTheOpeningPostUntilItsRowArrives() {
        var range = segment("x0:1", 1, .closed, reason: .migration)
        range.range = SegmentRange(from: "m-1", to: "m-9")
        range.lastAt = 3_600_000
        let lead = Topics.lead(
            botId: "b", chatId: "c3", segments: [range], decisions: [],
            currentPost: (at: 3 * 3_600_000, reason: .owner), zone: utc)
        guard case .divider(let divider) = lead.last else { return XCTFail("no divider") }
        XCTAssertEqual(divider.segmentId, "c3")
        XCTAssertEqual(divider.reason, "you started it")
        // Between two ranges of the old chat: no digest to show.
        var second = range
        second.id = "x0:2"
        second.seq = 2
        let between = Topics.lead(botId: "b", chatId: "c3", segments: [range, second], decisions: [])
        guard case .divider(let middle) = between[1] else { return XCTFail("no divider") }
        XCTAssertNil(middle.digestChatId)
    }

    func testCardsSayWhenWhatAndHowFarTheSummaryGot() throws {
        var row = segment("c1", 1, .closed, opened: 1_764_230_400_000)
        row.firstAt = 1_764_230_400_000
        row.lastAt = 1_764_280_800_000
        row.entries = 120
        row.summaryState = .running
        var card = TopicCardModel(row, decisions: [], zone: utc)
        XCTAssertEqual(card.title, "Topic 1")
        XCTAssertEqual(card.when, "27 Nov 08:00–22:00")
        XCTAssertEqual(card.size, "120 messages")
        XCTAssertTrue(card.summarizing)
        XCTAssertNil(card.summary)
        row.summary = "Shipped it."
        row.summaryState = .fallback
        let decision = try JSONDecoder().decode(
            TopicDecision.self,
            from: Data(
                #"{"id":"d","botId":"b","at":1,"recordedAt":1,"text":"t","words":"w","segmentId":"c1","chatId":"c1"}"#
                    .utf8))
        card = TopicCardModel(row, decisions: [decision], zone: utc)
        XCTAssertEqual(card.summary, "Shipped it.")
        XCTAssertTrue(card.fallback)
        XCTAssertFalse(card.summarizing)
        XCTAssertEqual(card.decisions, 1)
        let day: Int64 = 86_400_000
        XCTAssertEqual(TopicDates.span(first: 1_764_230_400_000, last: 1_764_230_400_000 + day, zone: utc), "27–28 Nov")
        XCTAssertEqual(
            TopicDates.span(first: 1_764_230_400_000, last: 1_764_230_400_000 + 5 * day, zone: utc), "27 Nov – 2 Dec")
        XCTAssertEqual(topicQuietWords(30 * 60_000), "30 min")
        XCTAssertEqual(topicQuietWords(72 * 3_600_000), "3 days")
    }

    func testALegacyRangeShowsOnlyItsEntries() {
        let entries = (0..<6).map { MessageEntry.fixture("m-\($0)", parts: []) }
        XCTAssertEqual(Topics.rangeEntries(entries, from: "m-2", to: "m-4").map(\.id), ["m-2", "m-3", "m-4"])
        XCTAssertEqual(Topics.rangeEntries(entries, from: "m-4", to: "m-9").map(\.id), ["m-4", "m-5"])
        XCTAssertTrue(Topics.rangeEntries(entries, from: "m-7", to: "m-9").isEmpty, "never the whole doc")
        XCTAssertEqual(Topics.doc(of: "x0:3"), "x0")
        XCTAssertEqual(Topics.doc(of: "c1"), "c1")
    }

    /// The pull-once cache keeps the most recently opened topics under its
    /// cap; the one being opened always stays.
    func testThePullOnceCacheEvictsTheLeastRecentlyOpened() {
        let entries = [
            TopicDocCache.Entry(id: "old", bytes: 40, usedAt: 1, complete: true),
            TopicDocCache.Entry(id: "mid", bytes: 40, usedAt: 2, complete: true),
            TopicDocCache.Entry(id: "new", bytes: 40, usedAt: 3, complete: false),
        ]
        XCTAssertEqual(TopicDocCache.evictions(entries, cap: 100, keep: "new"), ["old"])
        XCTAssertEqual(TopicDocCache.evictions(entries, cap: 50, keep: "old"), ["mid", "new"])
        XCTAssertEqual(TopicDocCache.evictions(entries, cap: 200, keep: nil), [])
        XCTAssertEqual(TopicDocCache.capBytes, 64 * 1024 * 1024)
    }

    /// A rollover gives the workspace chat a new screen: the draft typed in
    /// the old topic is handed to the new one once.
    func testTheDraftMovesWithTheChatToTheNewTopic() {
        let carry = TopicDraftCarry()
        carry.note(botId: "b", chatId: "c1", text: "half a thought")
        XCTAssertNil(carry.take(botId: "b", from: "c2"), "only the topic it was typed in")
        XCTAssertEqual(carry.take(botId: "b", from: "c1"), "half a thought")
        XCTAssertNil(carry.take(botId: "b", from: "c1"), "taken once")
        carry.note(botId: "b", chatId: "c1", text: "sent")
        carry.note(botId: "b", chatId: "c1", text: "  ")
        XCTAssertNil(carry.take(botId: "b", from: "c1"), "a cleared draft carries nothing")
    }

    /// A plan card in a closed topic finds its plan after it moved on with
    /// the current topic (`work.chatId` changed).
    func testAClosedTopicsPlanCardFindsItsMovedPlan() throws {
        let work = try JSONDecoder().decode(
            BotWork.self,
            from: Data(
                #"{"id":"w","botId":"b","title":"Ship","chatId":"c2","toolCallId":"call-1","createdAt":1,"state":"running"}"#
                    .utf8))
        var records = BotRecords()
        records.work = [work]
        XCTAssertEqual(records.plan(forCall: "call-1", chatId: "c1")?.id, "w")
        var untracked = work
        untracked.id = "u"
        untracked.toolCallId = nil
        records.work = [untracked]
        XCTAssertEqual(records.plan(forCall: "call-9", chatId: "c1", botId: "b", title: "Ship")?.id, "u")
        XCTAssertNil(records.plan(forCall: "call-9", chatId: "c1", title: "Ship"))
    }

    /// The decision tools read as quiet chips, the decision as the detail.
    func testTheDecisionToolsAreQuietChips() {
        let record = RenderToolCall(tag: "unknown", fields: ["name": "record_decision", "decision": "Ship via PR"])
        XCTAssertEqual(record.chipLabel, "Decision recorded")
        XCTAssertEqual(record.chipDetail, "Ship via PR")
        XCTAssertEqual(record.chipSymbol, "flag")
        let list = RenderToolCall(tag: "unknown", fields: ["name": "list_decisions"])
        XCTAssertEqual(list.chipLabel, "Decisions")
        XCTAssertEqual(list.chipDetail, "all")
    }
}
