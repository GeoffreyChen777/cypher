// The permission card (docs/design/permission-card.md) against
// protocol/vectors/permission-card-v1.json — the rows the policy builds
// (pi-runtime/tools/permission-card-vectors.test.mjs), cypher-proto decodes
// (crates/proto/tests/permission_card_vectors.rs) and the desktop renders:
// every row in both languages renders exactly its `lines`, tone included;
// the fallback row reads through today's parser; a card that doesn't decode
// costs the prompt nothing else.

import XCTest

@testable import Cypher

final class PermissionCardVectorTests: XCTestCase {
    private func cases() throws -> [[String: Any]] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/permission-card-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        return try XCTUnwrap(root["cases"] as? [[String: Any]])
    }

    private func decode<T: Decodable>(_ type: T.Type, _ value: Any) throws -> T {
        try JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: value))
    }

    /// The row's prompt as the chat doc holds it (an Input part's question).
    private func question(_ row: [String: Any]) throws -> UserInputQuestion {
        try decode(
            UserInputQuestion.self,
            [
                "id": "q", "header": "Permission", "question": try XCTUnwrap(row["question"] as? String),
                "options": try XCTUnwrap(row["options"] as? [String]), "permission": try XCTUnwrap(row["permission"]),
            ] as [String: Any])
    }

    func testEveryCardRendersItsLinesInBothLanguages() throws {
        var rendered = 0
        for row in try cases() {
            let name = try XCTUnwrap(row["name"] as? String)
            let prompt = try question(row)
            guard let lines = row["lines"] as? [String: [String: Any]] else {
                XCTAssertNil(prompt.permission?.card, name)
                continue
            }
            let card = try XCTUnwrap(prompt.permission?.card, "\(name): the card decodes")
            for (lang, expect) in lines {
                let shown = PermissionCardModel(card, lang: lang).lines
                let want = PermissionCardModel.Lines(
                    heading: expect["heading"] as? String,
                    category: try XCTUnwrap(expect["category"] as? String),
                    header: try XCTUnwrap(expect["header"] as? String), tone: try XCTUnwrap(expect["tone"] as? String),
                    title: try XCTUnwrap(expect["title"] as? String),
                    relation: try XCTUnwrap(expect["relation"] as? [String]),
                    why: try XCTUnwrap(expect["why"] as? String),
                    fold: try XCTUnwrap(expect["fold"] as? String),
                    bodyLabel: expect["bodyLabel"] as? String,
                    details: try XCTUnwrap(expect["details"] as? String),
                    more: try XCTUnwrap(expect["more"] as? [String]))
                XCTAssertEqual(shown, want, "\(name) [\(lang)]")
                rendered += 1
            }
            // The card's own language is what the surfaces show.
            XCTAssertEqual(PermissionCardModel(card), PermissionCardModel(card, lang: card.lang), name)
            // The Needs you card's title: the shown title as plain text.
            let request = try XCTUnwrap(PermissionRequest(prompt), name)
            XCTAssertEqual(
                AskingCard.permissionTitle(prompt, request),
                PermissionCardModel(card).title.map(\.text).joined(), name)
            // The buttons come from the options, card or not.
            XCTAssertEqual(
                PermissionRequest.shownOptions(prompt.options).map(\.label).sorted(), prompt.options.sorted(), name)
        }
        XCTAssertEqual(rendered, 34, "seventeen card rows, two languages each")
    }

    /// The formal layout's rows split into label and value, as the desktop's
    /// `field_parts`; the header joins the heading and the category; a card
    /// from an earlier Runtime (no heading) keeps the earlier layout.
    func testFieldsSplitAndAnEarlierCardKeepsItsLayout() throws {
        let row = try XCTUnwrap(try cases().first { ($0["permission"] as? [String: Any])?["card"] != nil })
        var card = try XCTUnwrap(try question(row).permission?.card)
        let model = PermissionCardModel(card, lang: "en")
        XCTAssertTrue(model.formal)
        XCTAssertEqual(model.header, "Permission request · Data leaves this machine")
        // The tone is the header's icon and nothing else: a floor case's
        // warning triangle, an ordinary card's shield.
        XCTAssertEqual(model.tone, .warning)
        XCTAssertEqual(model.tone.icon, .dangerTriangle)
        XCTAssertEqual(PermissionCardModel.Tone.neutral.icon, .shieldCheck)
        XCTAssertEqual(
            model.relation.map { PermissionCardModel.field($0).label },
            ["Requested by", "Target", "Purpose", "Effect", "Reversibility"])
        XCTAssertEqual(PermissionCardModel.field(PermissionCardModel(card, lang: "zh").relation[0]).label, "请求方")
        XCTAssertEqual(PermissionCardModel(card, lang: "zh").header, "权限请求 · 数据离开本机")
        card.text.en.heading = nil
        card.text.en.bodyLabel = nil
        card.text.en.more = []
        let earlier = PermissionCardModel(card, lang: "en")
        XCTAssertFalse(earlier.formal)
        XCTAssertEqual(earlier.header, earlier.category)
        XCTAssertNil(PermissionCardModel.field([.init(text: "x", style: .plain)]).label)
    }

    /// One tone rule for the card header and the Needs you item
    /// (permission-card-3b): every row's card reads as its `tone`, the
    /// Needs you card of a permission prompt draws that icon, and a session
    /// row's ask carries it (`SessionAsk.tone`, as the engine writes it).
    func testTheNeedsYouGlyphFollowsTheCardHeadersToneRule() throws {
        for row in try cases() {
            let name = try XCTUnwrap(row["name"] as? String)
            let prompt = try question(row)
            guard let card = prompt.permission?.card else {
                XCTAssertEqual(AskingCard.permissionTone(prompt), .neutral, "\(name): no card, neutral")
                continue
            }
            let lines = try XCTUnwrap(row["lines"] as? [String: [String: Any]])
            let want = try XCTUnwrap(lines["en"]?["tone"] as? String)
            XCTAssertEqual(PermissionCardModel.Tone(card).rawValue, want, name)
            XCTAssertEqual(AskingCard.permissionTone(prompt), PermissionCardModel(card).tone, name)
        }
        func ask(_ json: String) throws -> PermissionCardModel.Tone? {
            PermissionCardModel.Tone(try XCTUnwrap(SessionAsk(try jsonFixture(json))))
        }
        XCTAssertEqual(try ask(#"{"requestId":"r","askedAt":1,"permission":"escalate","tone":"warning"}"#), .warning)
        XCTAssertEqual(try ask(#"{"requestId":"r","askedAt":1,"permission":"escalate","tone":"neutral"}"#), .neutral)
        XCTAssertEqual(
            try ask(#"{"requestId":"r","askedAt":1,"permission":"escalate"}"#), .neutral, "an engine before the tone")
        XCTAssertEqual(
            try ask(#"{"requestId":"r","askedAt":1,"permission":"escalate","tone":"critical"}"#), .neutral,
            "a newer tone reads as neutral")
        XCTAssertNil(try ask(#"{"requestId":"r","askedAt":1}"#), "a question")
        XCTAssertNil(
            try ask(#"{"requestId":"goal:g","askedAt":1,"goal":{"goalId":"g","objective":"o"}}"#), "a blocked goal")
    }

    /// The header never names who asks (permission-card-3b): a subagent's
    /// request reads "Permission request · <category>" like any other.
    func testTheHeaderNeverNamesTheAgent() {
        let text = PermissionCardModel.headerText(
            heading: "Permission request", category: "Publish", font: { Theme.sans(13, weight: $0) })
        XCTAssertEqual(String(text.characters), "Permission request · Publish")
    }

    func testAMissingLanguageFallsBackToEnglish() throws {
        let row = try XCTUnwrap(try cases().first { ($0["permission"] as? [String: Any])?["card"] != nil })
        var card = try XCTUnwrap(try question(row).permission?.card)
        card.text.zh = nil
        card.lang = "zh"
        XCTAssertEqual(PermissionCardModel(card), PermissionCardModel(card, lang: "en"))
        card.lang = "fr"
        XCTAssertEqual(PermissionCardModel(card).category, card.text.en.risk)
    }

    /// The row without a card renders as today: `PermissionRequest` over
    /// the plain text, as its `fallback` says.
    func testTheFallbackRowReadsThroughTodaysParser() throws {
        let row = try XCTUnwrap(try cases().first { $0["fallback"] != nil })
        let prompt = try question(row)
        XCTAssertNil(prompt.permission?.card)
        XCTAssertEqual(prompt.permission?.toolCallId, "call-1")
        let expect = try XCTUnwrap(row["fallback"] as? [String: Any])
        let request = try XCTUnwrap(PermissionRequest(prompt))
        XCTAssertEqual(request.question, expect["question"] as? String)
        XCTAssertEqual(
            request.rows.map { [$0.kind.rawValue, $0.value] }, try XCTUnwrap(expect["rows"] as? [[String]]))
        XCTAssertEqual(
            request.sentences.map { [$0.kind.rawValue, $0.value] }, try XCTUnwrap(expect["sentences"] as? [[String]]))
        XCTAssertNil(request.block)
        XCTAssertTrue(expect["block"] is NSNull)
        XCTAssertEqual(request.serious, expect["serious"] as? Bool)
        XCTAssertEqual(AskingCard.permissionTitle(prompt, request), request.question)
    }

    /// A card that doesn't decode is no card: the question, its kind and
    /// its call survive, and the prompt reads as before.
    func testABadCardIsNilAndCostsNothingElse() throws {
        let row = try XCTUnwrap(try cases().first { ($0["permission"] as? [String: Any])?["card"] != nil })
        let bad: [Any] = [
            "not a card", 7, ["version": 1, "lang": "en"] as [String: Any],
            ["version": "one", "lang": "en", "category": "x"] as [String: Any],
        ]
        for card in bad {
            var permission = try XCTUnwrap(row["permission"] as? [String: Any])
            permission["card"] = card
            var broken = row
            broken["permission"] = permission
            let prompt = try question(broken)
            XCTAssertNil(prompt.permission?.card, "\(card)")
            XCTAssertEqual(prompt.permission?.kind, permission["kind"] as? String)
            XCTAssertEqual(prompt.permission?.toolCallId, permission["toolCallId"] as? String)
            XCTAssertEqual(prompt.question, row["question"] as? String)
            XCTAssertEqual(prompt.options, row["options"] as? [String])
            XCTAssertNotNil(PermissionRequest(prompt), "today's card")
        }
        // A list of questions with a bad card among them still decodes whole.
        var permission = try XCTUnwrap(row["permission"] as? [String: Any])
        permission["card"] = ["text": [Any]()] as [String: Any]
        let list = try decode(
            [UserInputQuestion].self,
            [
                ["id": "a", "header": "", "question": "Which?", "options": ["x"]],
                [
                    "id": "b", "header": "", "question": row["question"] as Any, "options": row["options"] as Any,
                    "permission": permission,
                ],
            ] as [[String: Any]])
        XCTAssertEqual(list.map(\.id), ["a", "b"])
        XCTAssertNil(list[1].permission?.card)
    }

    /// An unknown field, category or mark is not an error: the card renders
    /// from its text.
    func testNewerValuesStillDecode() throws {
        let row = try XCTUnwrap(try cases().first { ($0["permission"] as? [String: Any])?["card"] != nil })
        var permission = try XCTUnwrap(row["permission"] as? [String: Any])
        var card = try XCTUnwrap(permission["card"] as? [String: Any])
        card["category"] = "brand-new"
        card["somethingLater"] = ["a": 1]
        card["details"] = ["body": [["text": "x", "mark": "a-new-mark"]]]
        permission["card"] = card
        var newer = row
        newer["permission"] = permission
        let decoded = try XCTUnwrap(try question(newer).permission?.card)
        XCTAssertEqual(decoded.category, "brand-new")
        let model = PermissionCardModel(decoded)
        XCTAssertEqual(model.lines.details, "[x]")
        XCTAssertEqual(model.detailsSpoken, "x (a new mark)")
    }

    /// The card round-trips as agent.rs writes it (flags only when set).
    func testACardEncodesAsTheProtoWritesIt() throws {
        for row in try cases() {
            guard let raw = (row["permission"] as? [String: Any])?["card"] else { continue }
            let card = try decode(PermissionCard.self, raw)
            let again = try JSONDecoder().decode(PermissionCard.self, from: JSONEncoder().encode(card))
            XCTAssertEqual(card, again)
            let segment =
                try JSONSerialization.jsonObject(
                    with: JSONEncoder().encode(PermissionCard.Segment(text: "a"))) as? [String: Any]
            XCTAssertEqual(segment?.keys.sorted(), ["text"])
        }
    }

    /// The demo's open prompts carry cards, so the demo shows the new card.
    @MainActor
    func testTheDemoPromptsCarryCards() throws {
        let demo = DemoDataset.standard()
        demo.addNeedsYouStates()
        let request = try XCTUnwrap(demo.sessionStore(for: DemoDataset.needsPermissionChatId).openInputRequest)
        let card = try XCTUnwrap(request.questions.first?.permission?.card)
        XCTAssertEqual(PermissionCardModel(card).tone, .warning)
        XCTAssertEqual(DemoDataset.sshStatusCard.lang, "en")
        XCTAssertEqual(PermissionCardModel(DemoDataset.sshStatusCard).tone, .neutral)
    }
}
