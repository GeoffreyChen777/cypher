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

    /// The decision tools read as quiet chips, the decision as the detail
    /// (the proto's tool table; tool-kinds-v1.json names the chips).
    func testTheDecisionToolsAreQuietChips() {
        let record = RenderToolCall(tag: "unknown", fields: ["name": "record_decision", "decision": "Ship via PR"])
        XCTAssertEqual(record.chipLabel, "Decision recorded")
        XCTAssertEqual(record.chipDetail, "Ship via PR")
        XCTAssertEqual(record.chipSymbol, "flag")
        let list = RenderToolCall(tag: "unknown", fields: ["name": "list_decisions"])
        XCTAssertEqual(list.chipLabel, "Checked decisions")
        XCTAssertEqual(list.chipDetail, "")
        XCTAssertEqual(list.chipSymbol, "flag")
        XCTAssertEqual(
            toolGroupSummary([
                ToolItem(id: "a", call: record, isError: false, resolved: true),
                ToolItem(id: "b", call: list, isError: false, resolved: true),
            ]),
            "Recorded a decision · looked over your work")
    }

    func testLiveTopicLeadReturnsOnlyCurrentDividerWithoutCards() {
        var first = segment("c1", 1, .closed, reason: .first, opened: 1_764_230_400_000)
        first.lastAt = 1_764_230_400_000 + 3_600_000
        let second = segment("c2", 2, .open, reason: .idle, opened: 1_764_230_400_000 + 8 * 3_600_000)
        let parallel = segment("c3", 3, .open, reason: .owner, opened: 1_764_230_400_000 + 9 * 3_600_000)

        let memo = TopicLeadMemo()
        let lead2 = memo.resolve(
            botId: "b", chatId: "c2", segments: [first, second, parallel], decisions: [], zone: utc)
        XCTAssertEqual(lead2.items.count, 1)
        guard case .divider(let div2) = lead2.items[0] else { return XCTFail("expected single divider") }
        XCTAssertEqual(div2.segmentId, "c2")
        XCTAssertEqual(div2.reason, "after 7 h quiet")
        XCTAssertEqual(div2.digestChatId, "c2")

        let lead3 = memo.resolve(
            botId: "b", chatId: "c3", segments: [first, second, parallel], decisions: [], zone: utc)
        XCTAssertEqual(lead3.items.count, 1)
        guard case .divider(let div3) = lead3.items[0] else { return XCTFail("expected single divider") }
        XCTAssertEqual(div3.segmentId, "c3")
        XCTAssertEqual(div3.reason, "you started it")

        // First/only topic has no divider.
        let single = memo.resolve(botId: "b", chatId: "c2", segments: [second], decisions: [], zone: utc)
        XCTAssertTrue(single.items.isEmpty)
    }

    func testNewTopicEmptyCanvasClassificationAndMetadata() throws {
        var first = segment("c1", 1, .closed, reason: .first, opened: 1_000)
        first.title = "Earlier topic"
        first.lastAt = 2_000
        var second = segment("c2", 2, .open, reason: .idle, opened: 2_000 + 3 * 3_600_000)
        second.prev = "c1"

        // First workspace (no other topics) -> workspaceStart.
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [], pendingSendsEmpty: true, lastMessageAt: nil, isLocked: false,
                botId: "b", chatId: "c2", segments: [second]),
            .workspaceStart)

        // Existing workspace empty new topic -> newTopic.
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [], pendingSendsEmpty: true, lastMessageAt: nil, isLocked: false,
                botId: "b", chatId: "c2", segments: [first, second]),
            .newTopic)

        // Hidden topic-opening post alone still shows newTopic canvas.
        let openingEntry = MessageEntry.fixture(
            "topic-c2",
            parts: [
                .post(
                    id: "p", text: "New topic.",
                    from: .topic(segmentId: "c2", prevSegmentId: "c1", reason: .idle))
            ])
        XCTAssertTrue(Topics.isTopicOpeningOnlyEntry(openingEntry))
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [openingEntry], pendingSendsEmpty: true, lastMessageAt: nil, isLocked: false,
                botId: "b", chatId: "c2", segments: [first, second]),
            .newTopic)

        // Pending send, locked chat, hydrating chat, or real message exits newTopic canvas.
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [openingEntry], pendingSendsEmpty: false, lastMessageAt: nil, isLocked: false,
                botId: "b", chatId: "c2", segments: [first, second]),
            .none)
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [], pendingSendsEmpty: true, lastMessageAt: 5_000, isLocked: false,
                botId: "b", chatId: "c2", segments: [first, second]),
            .hydrating)
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [], pendingSendsEmpty: true, lastMessageAt: nil, isLocked: true,
                botId: "b", chatId: "c2", segments: [first, second]),
            .none)
        let userEntry = MessageEntry.fixture("m1", parts: [.text(id: "t1", text: "hi")])
        XCTAssertFalse(Topics.isTopicOpeningOnlyEntry(userEntry))
        XCTAssertEqual(
            WorkspaceEmptyCanvasKind.resolve(
                entries: [openingEntry, userEntry], pendingSendsEmpty: true, lastMessageAt: nil, isLocked: false,
                botId: "b", chatId: "c2", segments: [first, second]),
            .none)

        // Auto-split metadata exposes splitReason + previousArchived + archivedCount + activeDecisionCount.
        let decision = try JSONDecoder().decode(
            TopicDecision.self,
            from: Data(
                #"{"id":"d1","botId":"b","at":10,"recordedAt":10,"text":"Keep neutral","words":"keep neutral","segmentId":"c1","chatId":"c1"}"#
                    .utf8))
        let autoInfo = NewTopicCanvasInfo.make(
            botId: "b", chatId: "c2", segments: [first, second], decisions: [decision], entries: [openingEntry])
        XCTAssertEqual(autoInfo.splitReason, "after 3 h quiet")
        XCTAssertEqual(autoInfo.previousArchived?.id, "c1")
        XCTAssertEqual(autoInfo.archivedCount, 1)
        XCTAssertEqual(autoInfo.activeDecisionCount, 1)

        // Manual new topic omits splitReason and previousArchived.
        var manual = second
        manual.reason = .owner
        let manualInfo = NewTopicCanvasInfo.make(
            botId: "b", chatId: "c2", segments: [first, manual], decisions: [decision], entries: [])
        XCTAssertNil(manualInfo.splitReason)
        XCTAssertNil(manualInfo.previousArchived)
        XCTAssertEqual(manualInfo.archivedCount, 1)
    }
}
