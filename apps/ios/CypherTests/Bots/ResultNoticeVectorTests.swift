// Result notices against protocol/vectors/result-notices-v1.json — the
// file crates/proto/tests/result_notices_vectors.rs runs for the desktop:
// the time a notice's card shows is when its job ended, not when its host
// got to writing the card (bot_records.rs `post_shown_at`).

import XCTest

@testable import Cypher

@MainActor
final class ResultNoticeVectorTests: XCTestCase {
    private func cases(_ section: String) throws -> [[String: Any]] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/result-notices-v1.json")
        let vector = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        return try XCTUnwrap(vector[section] as? [[String: Any]], section)
    }

    private func int(_ value: Any?) -> Int64? {
        (value as? NSNumber)?.int64Value
    }

    func testShownAtVectors() throws {
        let cases = try cases("shownAt")
        XCTAssertGreaterThanOrEqual(cases.count, 12)
        var moved = 0
        var kept = 0
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let from = try JSONDecoder().decode(
                BotPost.self, from: JSONSerialization.data(withJSONObject: try XCTUnwrap(vector["from"])))
            let entryAt = try XCTUnwrap(int(vector["entryAt"]), name)
            let expect = try XCTUnwrap(int(vector["expect"]), name)
            XCTAssertEqual(from.endedAt, int(vector["endedAt"]), "\(name): endedAt")
            XCTAssertEqual(from.shownAt(entryAt: entryAt), expect, name)

            // The row a transcript draws carries the same answer: the strip
            // rides under the entry's last row, which is the card (or, for a
            // source this app doesn't know, its text; a topic's opening post
            // draws no message).
            let entry = MessageEntry.fixture(
                "post", parts: [.post(id: "p0", text: "What it wrote.", from: from)], createdAt: entryAt)
            XCTAssertEqual(TranscriptRowBuilder.stripTime(entry), expect, "\(name): strip")
            XCTAssertEqual(entry.createdAt, entryAt, "\(name): the entry keeps its own time")
            let rows = buildRows([entry])
            switch from {
            case .work, .routine:
                XCTAssertEqual(rows.count, 1, "\(name): one card")
                guard let row = rows.first, case .botPost = row.kind else {
                    XCTFail("\(name): a card")
                    continue
                }
                XCTAssertEqual(row.timestamp, expect, "\(name): row")
            case .unknown:
                XCTAssertEqual(rows.last?.timestamp, expect, "\(name): row")
            case .topic:
                XCTAssertNil(rows.last?.timestamp, "\(name): nothing dated is drawn")
            }
            if expect == entryAt { kept += 1 } else { moved += 1 }
        }
        // The file proves both halves of the rule.
        XCTAssertGreaterThanOrEqual(moved, 4)
        XCTAssertGreaterThanOrEqual(kept, 4)
    }
}
