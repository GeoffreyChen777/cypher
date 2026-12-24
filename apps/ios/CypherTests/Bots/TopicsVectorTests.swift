// A workspace chat in topics (docs/design/workspace-segments.md) against
// protocol/vectors/workspace-topics-v1.json — the same sections the
// engine (crates/proto/tests/topics_vectors.rs) and the desktop
// (transcript/topic_card.rs, shell/bots/history.rs) read: rows as written
// and what a reader derives, markers and posts, the timeline, the
// decisions' order, where a search hit opens, and the quiet card's date,
// abstract, detail line and decisions.

import XCTest

@testable import Cypher

final class TopicsVectorTests: XCTestCase {
    private func vector() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/workspace-topics-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func decode<T: Decodable>(_ type: T.Type, _ value: Any) throws -> T {
        try JSONDecoder().decode(
            T.self, from: JSONSerialization.data(withJSONObject: value, options: .fragmentsAllowed))
    }

    private func cases(_ section: String) throws -> [[String: Any]] {
        try XCTUnwrap(try vector()[section] as? [[String: Any]], section)
    }

    func testRows() throws {
        for row in try cases("rows") {
            let name = try XCTUnwrap(row["name"] as? String)
            let expect = try XCTUnwrap(row["expect"] as? [String: Any])
            let fields = try XCTUnwrap(row["fields"])
            switch row["kind"] as? String {
            case "botSegments":
                let segment = try decode(BotSegment.self, fields)
                XCTAssertEqual(segment.cardTitle, expect["cardTitle"] as? String, name)
                XCTAssertEqual(TopicCardModel(segment, decisions: []).title, expect["cardTitle"] as? String, name)
                if let state = expect["state"] as? String { XCTAssertEqual(segment.state.rawValue, state, name) }
                if let reason = expect["reason"] as? String { XCTAssertEqual(segment.reason.rawValue, reason, name) }
                if let summary = expect["summaryState"] as? String {
                    XCTAssertEqual(segment.summaryState.rawValue, summary, name)
                }
            case "botDecisions":
                let decision = try decode(TopicDecision.self, fields)
                XCTAssertEqual(decision.shownText, expect["shownText"] as? String, name)
                XCTAssertEqual(decision.isActive, expect["active"] as? Bool, name)
                if let source = expect["source"] as? String { XCTAssertEqual(decision.source.rawValue, source, name) }
            default:
                XCTFail("\(name): kind")
            }
        }
    }

    func testThreadsAndPosts() throws {
        for thread in try cases("threads") {
            let name = try XCTUnwrap(thread["name"] as? String)
            let expect = try XCTUnwrap(thread["expect"] as? [String: Any])
            let marker = try decode(BotChatMarker.self, try XCTUnwrap(thread["bot"]))
            XCTAssertEqual(marker.isMain, expect["isMain"] as? Bool, name)
            XCTAssertEqual(marker.isBotThread, expect["isBotThread"] as? Bool, name)
            XCTAssertEqual(marker.thread == .segment, expect["thread"] as? String == "segment", name)
            var chat = Chat(id: "c", deviceId: "d", archived: false, createdAt: 0)
            chat.bot = marker
            // A closed topic is history: read-only, never the workspace chat.
            XCTAssertEqual(chat.isWorkspaceChat, expect["isMain"] as? Bool, name)
            XCTAssertEqual(chat.isReadOnlyThread, !(expect["isMain"] as? Bool ?? true), name)
        }
        for post in try cases("posts") {
            let name = try XCTUnwrap(post["name"] as? String)
            let part = try XCTUnwrap(post["part"] as? [String: Any])
            let from = try decode(BotPost.self, try XCTUnwrap(part["from"]))
            let expect = try XCTUnwrap(post["expect"] as? [String: Any])
            guard case .topic(let segmentId, _, _) = from else { return XCTFail("\(name): not a topic post") }
            XCTAssertEqual(segmentId, expect["divider"] as? String, name)
            XCTAssertEqual(expect["showText"] as? Bool, false)
            XCTAssertNil(BotPostNotice(from), "\(name): no result card")
            // It draws no row: the divider stands in for its text.
            let entry = MessageEntry.fixture(
                "topic-\(segmentId)", parts: [.post(id: "p", text: part["text"] as? String ?? "", from: from)],
                createdAt: 5)
            let rows = buildRows([entry])
            XCTAssertTrue(rows.isEmpty, "\(name): \(rows.map(\.id))")
            XCTAssertEqual(Topics.openingPost([entry], chatId: segmentId)?.at, 5)
        }
    }

    func testTimeline() throws {
        for vector in try cases("timeline") {
            let name = try XCTUnwrap(vector["name"] as? String)
            let bot = try XCTUnwrap(vector["bot"] as? [String: Any])
            let botId = try XCTUnwrap(bot["id"] as? String)
            let chatId = try XCTUnwrap(bot["chatId"] as? String)
            let segments = try decode([BotSegment].self, try XCTUnwrap(vector["segments"]))
            let got: [[String]] = Topics.timeline(botId: botId, chatId: chatId, segments: segments).map {
                switch $0 {
                case .card(let id): ["card", id]
                case .divider(let id): ["divider", id]
                case .current(let id): ["current", id]
                }
            }
            let expect = try XCTUnwrap(vector["expect"] as? [[String]])
            XCTAssertEqual(got, expect, name)
            let lead: [[String]] = Topics.lead(botId: botId, chatId: chatId, segments: segments, decisions: []).map {
                switch $0 {
                case .card(let card): ["card", card.id]
                case .divider(let divider): ["divider", divider.segmentId]
                }
            }
            XCTAssertEqual(lead, expect.filter { $0.first != "current" }, "\(name): lead")
        }
    }

    func testDecisionsOrder() throws {
        for vector in try cases("decisionsOrder") {
            let decisions = try decode([TopicDecision].self, try XCTUnwrap(vector["decisions"]))
            let got = Topics.activeDecisions(decisions, of: try XCTUnwrap(vector["bot"] as? String)).map(\.id)
            XCTAssertEqual(got, vector["expect"] as? [String])
        }
    }

    func testSearchHitsOpenWhereTheySay() throws {
        let rows = try cases("rows").filter { $0["kind"] as? String == "botSegments" }
            .map { try decode(BotSegment.self, try XCTUnwrap($0["fields"])) }
        for vector in try cases("searchHits") {
            let name = try XCTUnwrap(vector["name"] as? String)
            let hit = try decode(TopicHit.self, try XCTUnwrap(vector["hit"]))
            let jump = TopicJump(hit: hit, segments: rows, currentChatId: "current-chat")
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any])
            XCTAssertEqual(jump.chatId, expect["open"] as? String, name)
            XCTAssertEqual(jump.entryId, expect["scrollTo"] as? String, name)
            let range = (expect["range"] as? [String]).map { SegmentRange(from: $0[0], to: $0[1]) }
            XCTAssertEqual(jump.range, range, name)
            XCTAssertFalse(jump.current, name)
        }
    }
    /// The words a card and a divider say (`labels`), in the owner's offset
    /// (cypher-proto `labels_match`, cypher-ui `labels_vectors`).
    func testLabels() throws {
        let labels = try XCTUnwrap(try vector()["labels"] as? [String: Any])
        func list(_ key: String) throws -> [[String: Any]] { try XCTUnwrap(labels[key] as? [[String: Any]], key) }
        func zone(_ vector: [String: Any]) throws -> TimeZone {
            try XCTUnwrap(TimeZone(secondsFromGMT: try XCTUnwrap(vector["utcOffsetMinutes"] as? Int) * 60))
        }
        func ms(_ value: Any?) -> Int64? { (value as? NSNumber)?.int64Value }
        for vector in try list("quiet") {
            let value = try XCTUnwrap(ms(vector["ms"]))
            XCTAssertEqual(topicQuietWords(value), vector["expect"] as? String, "\(value)")
        }
        for vector in try list("spans") {
            let name = try XCTUnwrap(vector["name"] as? String)
            let got = TopicDates.span(
                first: try XCTUnwrap(ms(vector["first"])), last: ms(vector["last"]), zone: try zone(vector))
            XCTAssertEqual(got, vector["expect"] as? String, name)
            // The card shows it so.
            var row = BotSegment(id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, reason: .idle, openedAt: 0)
            row.firstAt = ms(vector["first"])
            row.lastAt = ms(vector["last"])
            XCTAssertEqual(TopicCardModel(row, decisions: [], zone: try zone(vector)).when, got, name)
        }
        for vector in try list("dividers") {
            let name = try XCTUnwrap(vector["name"] as? String)
            let got = TopicDates.divider(at: try XCTUnwrap(ms(vector["at"])), zone: try zone(vector))
            XCTAssertEqual(got, vector["expect"] as? String, name)
        }
        for vector in try list("reasons") {
            let name = try XCTUnwrap(vector["name"] as? String)
            let segment = try decode(BotSegment.self, try XCTUnwrap(vector["segment"]))
            let previous = try (vector["prev"] as? [String: Any]).map { try decode(BotSegment.self, $0) }
            XCTAssertEqual(topicDividerReason(segment, previous: previous), vector["expect"] as? String, name)
        }
        let counts = try list("counts")
        for vector in counts {
            if let n = vector["messages"] as? Int {
                XCTAssertEqual(topicMessagesLabel(n), vector["expect"] as? String, "\(n) messages")
            }
            if let n = vector["decisions"] as? Int {
                XCTAssertEqual(topicDecisionsLabel(n), vector["expect"] as? String, "\(n) decisions")
            }
        }
        XCTAssertGreaterThanOrEqual(counts.count, 4)
    }

    /// The quiet card (`cardDate`, `abstractCols`, `summaryAbstract`,
    /// `cardDetail`, `cardDecisions`): its one date, the columns its own
    /// width holds, the abstract that ends at a whole sentence within them,
    /// the forensic line its expanded state keeps, and the decisions it
    /// stands for — the same rules as bot_topics.rs.
    func testQuietCard() throws {
        func zone(_ vector: [String: Any]) throws -> TimeZone {
            try XCTUnwrap(TimeZone(secondsFromGMT: try XCTUnwrap(vector["utcOffsetMinutes"] as? Int) * 60))
        }
        func ms(_ value: Any?) -> Int64? { (value as? NSNumber)?.int64Value }
        func row(_ id: String, _ botId: String) -> BotSegment {
            BotSegment(id: id, botId: botId, chatId: id, seq: 1, state: .closed, reason: .idle, openedAt: 1)
        }
        func decision(_ id: String, _ segment: BotSegment, at: Int64) throws -> TopicDecision {
            try decode(
                TopicDecision.self,
                [
                    "id": id, "botId": segment.botId, "at": at, "recordedAt": at, "text": "decision \(id)",
                    "words": "words \(id)", "segmentId": segment.id, "chatId": segment.chatId,
                ] as [String: Any])
        }

        let dates = try cases("cardDate")
        for vector in dates {
            let name = try XCTUnwrap(vector["name"] as? String)
            let got = TopicDates.card(
                at: try XCTUnwrap(ms(vector["at"])), now: try XCTUnwrap(ms(vector["now"])),
                zone: try zone(vector))
            XCTAssertEqual(got, vector["expect"] as? String, name)
        }
        XCTAssertEqual(dates.count, 5)

        // The width arithmetic: a card's columns from its own layout.
        let widths = try cases("abstractCols")
        for vector in widths {
            let name = try XCTUnwrap(vector["name"] as? String)
            let got = TopicLimits.abstractCols(
                width: try XCTUnwrap((vector["widthPx"] as? NSNumber)?.doubleValue, name),
                fontPx: try XCTUnwrap((vector["fontPx"] as? NSNumber)?.doubleValue, name))
            XCTAssertEqual(got, vector["expect"] as? Int, name)
        }
        XCTAssertFalse(widths.isEmpty)
        XCTAssertEqual(TopicLimits.abstractCols(width: .nan, fontPx: 13), 0)
        XCTAssertEqual(TopicLimits.abstractCols(width: .infinity, fontPx: 13), 0)

        // Every row of the table on its own budget: each case names the
        // columns its card has, the narrow ones as much as the wide one.
        let abstracts = try cases("summaryAbstract")
        var budgets = Set<Int>()
        for vector in abstracts {
            let name = try XCTUnwrap(vector["name"] as? String)
            let summary = vector["summary"] as? String
            let lines = try XCTUnwrap(vector["lines"] as? Int, name)
            let cols = try XCTUnwrap(vector["cols"] as? Int, name)
            budgets.insert(cols)
            let (text, cut) = topicSummaryAbstract(summary, lines: lines, cols: cols)
            XCTAssertEqual(text, vector["expect"] as? String, name)
            XCTAssertEqual(cut, vector["cut"] as? Bool, name)
            // The card is handed the same columns, so it carries the same
            // words — and so does the fitted text when the drawing agrees.
            var segment = row("c1", "b")
            segment.summary = summary
            let card = TopicCardModel(segment, decisions: [])
            let drawn = card.abstract(cols: cols, lines: lines)
            XCTAssertEqual(drawn.text, text, name)
            XCTAssertEqual(drawn.cut, cut, name)
            let fitted = card.abstract(cols: cols, lines: lines) { _ in true }
            XCTAssertEqual(fitted.text, text, name)
            XCTAssertEqual(fitted.cut, cut, name)
            if cut, !text.isEmpty {
                // A cut abstract says so: its own sentence mark, or the '…'
                // — and only one of the two, never "…for the class.…".
                XCTAssertTrue(topicAbstractEndsSentence(text), "\(name): a cut abstract ends on a mark")
                if text.hasSuffix("…") {
                    XCTAssertFalse(
                        topicAbstractEndsSentence(String(text.dropLast())),
                        "\(name): a sentence's mark and an '…' after it")
                }
            } else if !cut {
                let trimmed = (summary ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                XCTAssertEqual(text.hasSuffix("…"), trimmed.hasSuffix("…"), "\(name): nothing cut, nothing added")
            }
        }
        XCTAssertFalse(abstracts.isEmpty)
        XCTAssertGreaterThan(budgets.count, 1, "narrow cards are in the table, not only the wide one")
        XCTAssertTrue(budgets.contains(TopicLimits.abstractCols))
        XCTAssertTrue(topicAbstractEndsSentence("这一步只改规则．"), "the full-width full stop")
        XCTAssertTrue(topicAbstractEndsSentence("你说“先合并”。"))
        XCTAssertTrue(topicAbstractEndsSentence("ship it (today.)"))
        XCTAssertFalse(topicAbstractEndsSentence("我们照着做了，"))
        XCTAssertFalse(topicAbstractEndsSentence(""))

        let details = try cases("cardDetail")
        for vector in details {
            let name = try XCTUnwrap(vector["name"] as? String)
            let segment = try decode(BotSegment.self, try XCTUnwrap(vector["segment"]))
            let count = try XCTUnwrap(vector["decisions"] as? Int)
            let tz = try zone(vector)
            XCTAssertEqual(topicCardDetail(segment, decisions: count, zone: tz), vector["expect"] as? String, name)
            let rows = try (0..<count).map { try decision("d\($0)", segment, at: Int64($0 + 1)) }
            let card = TopicCardModel(segment, decisions: rows, zone: tz)
            XCTAssertEqual(card.detail, vector["expect"] as? String, name)
            if let title = vector["expectTitle"] as? String { XCTAssertEqual(card.title, title, name) }
        }
        XCTAssertEqual(details.count, 7)

        let listed = try cases("cardDecisions")
        for vector in listed {
            let name = try XCTUnwrap(vector["name"] as? String)
            let botId = try XCTUnwrap(vector["bot"] as? String)
            let segmentId = try XCTUnwrap(vector["segmentId"] as? String)
            let rows = try decode([TopicDecision].self, try XCTUnwrap(vector["decisions"]))
            let expect = try XCTUnwrap(vector["expect"] as? [String])
            XCTAssertEqual(Topics.cardDecisions(rows, of: botId, segmentId: segmentId).map(\.id), expect, name)
            // The open card lists every one of them; a resting one counts
            // them on one line, and has none with nothing to count.
            let card = TopicCardModel(row(segmentId, botId), decisions: rows)
            XCTAssertEqual(card.decisionRows.map(\.id), expect, name)
            XCTAssertEqual(card.decisions, expect.count, name)
            XCTAssertEqual(card.countLine == nil, expect.isEmpty, name)
        }
        XCTAssertEqual(listed.count, 6)
        // The wide card's columns are the ones the constant names.
        XCTAssertEqual(TopicLimits.abstractCols, 92)
        XCTAssertEqual(TopicLimits.abstractLines, 2)
    }

    /// Markdown as card text (`plainText`): the lines an open card shows
    /// and the paragraph an abstract, a decision and the owner's words are
    /// drawn as — bot_topics.rs `topic_plain_text` / `topic_plain_paragraph`.
    /// What a topic shows in place of a summary it doesn't have yet
    /// (`summaryNote`, desktop `summary_note_vectors`): the card model says
    /// the same.
    func testSummaryNote() throws {
        let all = try cases("summaryNote")
        XCTAssertGreaterThanOrEqual(all.count, 8)
        for item in all {
            let name = try XCTUnwrap(item["name"] as? String)
            let segment = try decode(BotSegment.self, try XCTUnwrap(item["segment"]))
            XCTAssertEqual(segment.summaryNote, item["expect"] as? String, name)
            XCTAssertEqual(TopicCardModel(segment, decisions: []).summaryNote, item["expect"] as? String, name)
        }
    }

    func testPlainText() throws {
        let plain = try cases("plainText")
        for vector in plain {
            let name = try XCTUnwrap(vector["name"] as? String)
            let markdown = try XCTUnwrap(vector["markdown"] as? String)
            XCTAssertEqual(topicPlainText(markdown), vector["text"] as? String, name)
            XCTAssertEqual(topicPlainParagraph(markdown), vector["paragraph"] as? String, name)
        }
        XCTAssertGreaterThanOrEqual(plain.count, 15)
        for vector in try cases("cardLanguage") {
            let name = try XCTUnwrap(vector["name"] as? String)
            XCTAssertEqual(
                topicTextIsChinese(try XCTUnwrap(vector["text"] as? String)), vector["expect"] as? Bool, name)
        }
        for vector in try cases("countLine") {
            let n = try XCTUnwrap(vector["decisions"] as? Int)
            let chinese = try XCTUnwrap(vector["chinese"] as? Bool)
            XCTAssertEqual(topicCardCountLine(n, chinese: chinese), vector["expect"] as? String, "\(n) \(chinese)")
        }
    }

    /// The whole resting shape (`restingCard`) through the card model: the
    /// abstract with no markdown in it, the count line (none for no
    /// decisions) in the card's language, and the open card's decisions as
    /// plain text — the same as the desktop's card.
    func testRestingCard() throws {
        let resting = try cases("restingCard")
        for vector in resting {
            let name = try XCTUnwrap(vector["name"] as? String)
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any])
            let cols = try XCTUnwrap(vector["cols"] as? Int)
            var segment = BotSegment(
                id: "c1", botId: "b", chatId: "c1", seq: 1, state: .closed, reason: .idle, openedAt: 1)
            segment.title = vector["title"] as? String
            segment.summary = vector["summary"] as? String
            let given = try XCTUnwrap(vector["decisions"] as? [[String: Any]])
            let rows = try given.enumerated().map { n, d in
                try decode(
                    TopicDecision.self,
                    [
                        "id": "d\(n)", "botId": "b", "at": n + 1, "recordedAt": n + 1, "text": d["text"] ?? "",
                        "words": d["words"] ?? "", "segmentId": "c1", "chatId": "c1",
                    ] as [String: Any])
            }
            let card = TopicCardModel(segment, decisions: rows)
            XCTAssertEqual(card.title, vector["title"] as? String, name)
            let abstract = card.abstract(cols: cols).text
            XCTAssertEqual(abstract, expect["abstract"] as? String, name)
            for mark in ["**", "`", "###"] { XCTAssertFalse(abstract.contains(mark), "\(name): \(mark)") }
            XCTAssertEqual(card.chinese, expect["chinese"] as? Bool, name)
            XCTAssertEqual(card.countLine, expect["countLine"] as? String, name)
            let shown = card.decisionRows.map {
                ["text": topicPlainParagraph($0.shownText), "words": topicPlainParagraph($0.words)]
            }
            XCTAssertEqual(shown, expect["decisions"] as? [[String: String]], name)
        }
        XCTAssertEqual(Set(resting.map { ($0["decisions"] as? [Any])?.count ?? -1 }).count, 3)
    }

    // MARK: - Parallel Topics Workspace vectors

    func testTopicColoursVectors() throws {
        let all = try cases("topicColours")
        XCTAssertGreaterThanOrEqual(all.count, 8)
        XCTAssertEqual(topicPalette.count, 6)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let seqs = try XCTUnwrap(vector["seqs"] as? [Int], name)
            let expect = try XCTUnwrap(vector["expect"] as? [Int], name)
            let expectOwn = try XCTUnwrap(vector["expectOwn"] as? [Int], name)
            let got = topicColours(seqs: seqs)
            XCTAssertEqual(got, expect, "\(name): topicColours")
            let own = seqs.map { topicColourIndex(seq: $0) }
            XCTAssertEqual(own, expectOwn, "\(name): topicColourIndex")
            if seqs.count <= topicPalette.count {
                XCTAssertEqual(Set(got).count, got.count, "\(name): collision-free up to 6")
            }
        }
    }

    func testOpenTopicsVectors() throws {
        let all = try cases("openTopics")
        XCTAssertGreaterThanOrEqual(all.count, 8)
        XCTAssertEqual(openTopicsSoftCap, 5)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let botId = try XCTUnwrap(vector["botId"] as? String, name)
            let primary = vector["primaryChat"] as? String
            let segments = try decode([BotSegment].self, try XCTUnwrap(vector["segments"], name))
            let activity = try decode([String: TopicActivity].self, try XCTUnwrap(vector["activity"], name))

            let got = openTopics(segments: segments, botId: botId, primaryChat: primary) { activity[$0] }
            XCTAssertEqual(got.map(\.chatId), vector["expect"] as? [String], "\(name): openTopics")

            let cap = openTopicsCap(segments: segments, botId: botId)
            XCTAssertEqual(cap.openCount, vector["expectOpenCount"] as? Int, "\(name): openCount")
            XCTAssertEqual(cap.reached, vector["expectSoftCapReached"] as? Bool, "\(name): softCapReached")
            XCTAssertEqual(cap.exceeded, vector["expectSoftCapExceeded"] as? Bool, "\(name): softCapExceeded")
        }
    }

    func testTopicSpineChildrenVectors() throws {
        let all = try cases("topicSpineChildren")
        XCTAssertGreaterThanOrEqual(all.count, 7)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let topicChatId = try XCTUnwrap(vector["topicChatId"] as? String, name)
            let works = try decode([BotWork].self, try XCTUnwrap(vector["works"], name))
            let routines = try decode([BotRoutine].self, try XCTUnwrap(vector["routines"], name))
            let asking = Set(try XCTUnwrap(vector["asking"] as? [String], name))

            let got = topicSpineChildren(topicChatId: topicChatId, works: works, routines: routines) {
                asking.contains($0)
            }
            let expect = try decode([TopicSpineChild].self, try XCTUnwrap(vector["expect"], name))
            XCTAssertEqual(got, expect, name)
            let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(got)) as? NSArray
            let expectedWire = try XCTUnwrap(vector["expect"] as? NSArray, name)
            XCTAssertEqual(encoded, expectedWire, "\(name): wire")
        }
    }

    func testStandingRoutinesVectors() throws {
        let all = try cases("standingRoutines")
        XCTAssertGreaterThanOrEqual(all.count, 5)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let botId = try XCTUnwrap(vector["botId"] as? String, name)
            let openTopicIds = try XCTUnwrap(vector["openTopicIds"] as? [String], name)
            let routines = try decode([BotRoutine].self, try XCTUnwrap(vector["routines"], name))

            let got = standingRoutines(routines, botId: botId, openTopicIds: openTopicIds)
            let expect = try XCTUnwrap(vector["expect"] as? [[String: Any]], name)
            XCTAssertEqual(got.count, expect.count, name)
            for (routine, exp) in zip(got, expect) {
                XCTAssertEqual(routine.id, exp["id"] as? String, name)
                XCTAssertEqual(standingRoutineIsUnread(routine), exp["unread"] as? Bool, "\(name): \(routine.id)")
            }
        }
    }

    func testNeedsYouTopicContextVectors() throws {
        let all = try cases("needsYouTopicContext")
        XCTAssertGreaterThanOrEqual(all.count, 6)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let botId = try XCTUnwrap(vector["botId"] as? String, name)
            let primary = vector["primaryChat"] as? String
            let records = try decode(BotRecords.self, try XCTUnwrap(vector["records"], name))
            let asking = Set(try XCTUnwrap(vector["asking"] as? [String], name))

            let got = aggregatedNeedsYou(records: records, botId: botId, primaryChat: primary) {
                asking.contains($0)
            }
            let expect = try decode([AggregatedNeedsYouItem].self, try XCTUnwrap(vector["expect"], name))
            XCTAssertEqual(got, expect, name)
            let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(got)) as? NSArray
            let expectedWire = try XCTUnwrap(vector["expect"] as? NSArray, name)
            XCTAssertEqual(encoded, expectedWire, "\(name): wire")
        }
    }

    func testParallelTopicsBackwardCompatibility() throws {
        let legacyRoutine = try decode(
            BotRoutine.self,
            [
                "id": "r-old",
                "botId": "b",
                "name": "Nightly",
                "prompt": "Check logs",
                "createdAt": 1_000,
                "updatedAt": 1_000,
                "lastRun": ["at": 2_000, "endedAt": 2_100, "outcome": "done"],
            ] as [String: Any])
        XCTAssertNil(legacyRoutine.topicChatId)
        XCTAssertNil(legacyRoutine.lastSeenRunAt)
        XCTAssertEqual(legacyRoutine.scope, .workspace)
        XCTAssertTrue(standingRoutineIsUnread(legacyRoutine))
        let wireR = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(legacyRoutine)) as? [String: Any])
        XCTAssertNil(wireR["topicChatId"])
        XCTAssertNil(wireR["lastSeenRunAt"])

        let legacyWork = try decode(
            BotWork.self,
            [
                "id": "w-old",
                "botId": "b",
                "title": "Old plan",
                "chatId": "c1",
                "state": "done",
                "createdAt": 1_000,
                "endedAt": 1_500,
            ] as [String: Any])
        XCTAssertNil(legacyWork.lastSeenAt)
        XCTAssertTrue(legacyWork.isUnread)
        let wireW = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(legacyWork)) as? [String: Any])
        XCTAssertNil(wireW["lastSeenAt"])

        let legacySeg = try decode(
            BotSegment.self,
            [
                "id": "c1",
                "botId": "b",
                "chatId": "c1",
                "seq": 1,
                "state": "open",
                "openedAt": 1_000,
            ] as [String: Any])
        XCTAssertNil(legacySeg.worktreePath)
        let wireS = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(legacySeg)) as? [String: Any])
        XCTAssertNil(wireS["worktreePath"])
    }
}
