// The run summary on iOS counts permission outcomes by
// protocol/vectors/tool-summary-v1.json (cypher-proto `tool_summary_vectors`
// and cypher-ui `tool_summary_vectors_on_the_desktop_header` run the same
// cases): the app's copy equals the vector, and each case's calls give the
// case's line.

import XCTest

@testable import Cypher

final class ToolSummaryTests: XCTestCase {
    private func vectorText() throws -> String {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-summary-v1.json")
        return try String(contentsOf: url, encoding: .utf8)
    }

    func testTheAppsCopyIsTheVector() throws {
        XCTAssertEqual(
            ToolSummaryData.json, try vectorText().trimmingCharacters(in: .newlines),
            "run scripts/gen-vector-swift.sh after editing the vector")
    }

    func testEveryCaseGivesItsLine() throws {
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(try vectorText().utf8)) as? [String: Any])
        let cases = try XCTUnwrap(vector["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let tools = try XCTUnwrap(item["tools"] as? [[String: Any]]).enumerated().map { ix, tool in
                var fields = (tool["call"] as? [String: AnyHashable]) ?? [:]
                let tag = fields.removeValue(forKey: "kind") as? String ?? ""
                var row = ToolItem(
                    id: "t\(ix)", call: RenderToolCall(tag: tag, fields: fields),
                    isError: tool["isError"] as? Bool ?? false, resolved: true)
                row.permission = (tool["outcome"] as? String)
                    .flatMap(ToolPermission.Outcome.init(rawValue:))
                    .map { ToolPermission(outcome: $0) }
                row.blockedFirst = tool["blockedFirst"] as? Bool ?? false
                return row
            }
            XCTAssertEqual(
                toolGroupSummary(tools, thoughts: item["thoughts"] as? Int ?? 0),
                item["summary"] as? String, name)
        }
    }
}
