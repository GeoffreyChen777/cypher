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

    /// `background`: which returned calls only launched work that runs on
    /// (their chip reads Started, audit A14a).
    func testBackgroundLaunchesReadAsStarted() throws {
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(try vectorText().utf8)) as? [String: Any])
        let cases = try XCTUnwrap(vector["background"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 4)
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let call = try XCTUnwrap(item["call"] as? [String: Any])
            var input: [String: KeptValue] = [:]
            for (key, value) in call["input"] as? [String: Any] ?? [:] {
                if let flag = value as? Bool, CFGetTypeID(value as CFTypeRef) == CFBooleanGetTypeID() {
                    input[key] = .bool(flag)
                } else if let text = value as? String {
                    input[key] = .string(text)
                }
            }
            let render = RenderToolCall(
                tag: try XCTUnwrap(call["kind"] as? String), fields: ["name": try XCTUnwrap(call["name"] as? String)],
                input: input)
            let started = try XCTUnwrap(item["started"] as? Bool)
            XCTAssertEqual(render.launchedInBackground, started, name)
            let row = ToolItem(id: "t", call: render, isError: false, resolved: true)
            XCTAssertEqual(row.status, started ? .started : .completed, name)
        }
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
