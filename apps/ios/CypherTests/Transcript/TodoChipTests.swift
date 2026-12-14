// The todo chip on iOS reads protocol/vectors/todo-chip-v1.json (cypher-proto
// `todo_chip_vectors` and cypher-ui `todo_chip_vectors_on_the_desktop_chip`
// run the same cases): the app's copy equals the vector, and each case's list,
// read from a doc tool part as SessionStore reads it, shows the case's text.

import Loro
import XCTest

@testable import Cypher

final class TodoChipTests: XCTestCase {
    private func vector() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/todo-chip-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testTheAppsCopyIsTheVector() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/todo-chip-v1.json")
        let vector = try String(contentsOf: url, encoding: .utf8)
        // The generated file indents each line by 8 spaces inside a raw string.
        XCTAssertEqual(
            TodoChipData.json, vector.trimmingCharacters(in: .newlines),
            "run scripts/gen-vector-swift.sh after editing the vector")
    }

    func testEveryCaseOnTheChipAsTheDocKeepsIt() throws {
        let cases = try XCTUnwrap(try vector()["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 4)
        for (ix, item) in cases.enumerated() {
            let name = try XCTUnwrap(item["name"] as? String)
            let call: [String: Any] = ["kind": "todo", "items": try XCTUnwrap(item["items"])]
            let json: [String: Any] = [
                "messages": [
                    [
                        "id": "a-\(ix)", "role": "assistant", "status": "complete", "createdAt": 1,
                        "parts": [["id": "acp-plan", "kind": "tool", "call": call, "isError": false]],
                    ]
                ]
            ]
            let root = try XCTUnwrap(LoroValue.fromJSON(json).mapValue)
            let entries = SessionStore.decodeEntries(root: root)
            guard case .tool(_, let tool, _, _) = try XCTUnwrap(entries.first?.parts.first) else {
                return XCTFail("\(name): no tool part")
            }
            // The label is the tool catalogue's (tool-display-v1.json), the vector owns the detail.
            XCTAssertEqual(tool.chipLabel, tool.toolDisplay.label, name)
            XCTAssertEqual(tool.chipLabel, "Tasks", name)
            XCTAssertEqual(tool.chipDetail, item["text"] as? String, name)
        }
    }

    func testCountsAloneFollowTheForms() {
        XCTAssertEqual(TodoChip.text(done: 0, total: 0), "No tasks")
        XCTAssertEqual(TodoChip.text(done: 2, total: 5), "2/5 done")
    }
}
