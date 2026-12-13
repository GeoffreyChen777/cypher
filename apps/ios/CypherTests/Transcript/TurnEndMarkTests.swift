import XCTest

@testable import Cypher

/// protocol/vectors/turn-end-marks-v1.json, which cypher-proto's
/// `turn_end_vectors` and the desktop's
/// `a_stopped_turn_ends_with_the_shared_mark` run too (round 6 N5).
@MainActor
final class TurnEndMarkTests: XCTestCase {
    func testAStoppedTurnEndsWithTheSharedMark() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/turn-end-marks-v1.json")
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(vector["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let status = try XCTUnwrap(MessageStatus(rawValue: XCTUnwrap(item["status"] as? String)))
            let kinds = try XCTUnwrap(item["parts"] as? [String])
            let parts: [MessagePart] = kinds.enumerated().map { ix, kind in
                switch kind {
                case "tool":
                    return .tool(
                        id: "p\(ix)", call: RenderToolCall(tag: "exec", fields: ["command": "ls"]),
                        isError: false, resolved: true)
                case "error": return .error(id: "p\(ix)", message: "Run interrupted by engine restart")
                default: return .text(id: "p\(ix)", text: "Partial")
                }
            }
            XCTAssertEqual(TurnEndMark.mark(status: status, parts: parts), item["mark"] as? String, name)
            let rows = buildRows([.fixture("m9", parts: parts, status: status)])
            let mark = rows.first { $0.id == "m9#stopped" }
            if let words = item["mark"] as? String {
                let row = try XCTUnwrap(mark, name)
                guard case .endMark(let label) = row.kind else { return XCTFail("\(name): a quiet rule") }
                XCTAssertEqual(label, words, name)
                // The segment's last row, so the strip rides under it.
                XCTAssertEqual(rows.last?.id, row.id, name)
                XCTAssertNotNil(row.timestamp, name)
            } else {
                XCTAssertNil(mark, name)
            }
        }
    }
}
