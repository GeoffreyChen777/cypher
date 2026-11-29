// The goal strip on the phone (docs/design/commands.md §3.8):
// `GoalStrip.from(frame:)` over protocol/vectors/goal-strip-v1.json (the
// desktop runs the same cases), and the strip read from a doc's `meta.goal`.

import XCTest

@testable import Cypher

final class GoalStripTests: XCTestCase {
    private func cases() throws -> [[String: Any]] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/goal-strip-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        return try XCTUnwrap(root["cases"] as? [[String: Any]])
    }

    func testVectors() throws {
        let all = try cases()
        XCTAssertGreaterThanOrEqual(all.count, 6)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let frame = try XCTUnwrap(vector["frame"] as? [String: Any])
            let strip = GoalStrip.from(frame: frame)
            guard let expect = vector["expect"] as? [String: Any] else {
                XCTAssertNil(strip, name)
                continue
            }
            let got = try XCTUnwrap(strip, name)
            XCTAssertEqual(got.objective, expect["objective"] as? String, name)
            XCTAssertEqual(got.status, expect["status"] as? String, name)
            XCTAssertEqual(got.detail, expect["detail"] as? String, name)
            XCTAssertEqual(got.actions.map(\.rawValue), expect["actions"] as? [String], name)
        }
    }

    /// The phone reads the goal from the doc, which has no status line: the
    /// goal's own status word shows.
    func testTheDocsGoalShowsItsStatusWord() throws {
        let json =
            #"{"id":"g","objective":"Ship it","status":"active","startedAt":1,"updatedAt":2,"waiting":{"reason":"CI","cause":"tool"}}"#
        let strip = try XCTUnwrap(GoalStrip.from(metaJSON: json))
        XCTAssertEqual(strip.status, "active")
        XCTAssertEqual(strip.detail, "CI")
        XCTAssertEqual(strip.actions, [.resume, .pause, .edit, .clear])
        XCTAssertNil(GoalStrip.from(metaJSON: nil))
        XCTAssertNil(GoalStrip.from(metaJSON: "not json"))
    }
}
