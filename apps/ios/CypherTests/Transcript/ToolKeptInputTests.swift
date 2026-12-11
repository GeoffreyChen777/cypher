// What a tool call kept of its input, read back as labelled lines
// (protocol/vectors/tool-kept-input-v1.json; cypher-proto `kept_lines_vectors`
// and cypher-doc `kept_input_vectors` check the same file).

import Loro
import XCTest

@testable import Cypher

final class ToolKeptInputTests: XCTestCase {
    private struct NoToolPart: Error {}

    private func cases() throws -> [[String: Any]] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-kept-input-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        return try XCTUnwrap(root["cases"] as? [[String: Any]])
    }

    /// The kept call as the phone decodes it from a doc tool part.
    private func decoded(_ call: Any, id: String) throws -> RenderToolCall {
        let json: [String: Any] = [
            "messages": [
                [
                    "id": "a-\(id)", "role": "assistant", "status": "complete", "createdAt": 1,
                    "parts": [["id": id, "kind": "tool", "call": call, "isError": false]],
                ]
            ]
        ]
        let root = try XCTUnwrap(LoroValue.fromJSON(json).mapValue)
        guard case .tool(_, let call, _, _) = try XCTUnwrap(SessionStore.decodeEntries(root: root).first?.parts.first)
        else { throw NoToolPart() }
        return call
    }

    func testKeptCallsReadAsTheVectorsLines() throws {
        var checked = 0
        for vector in try cases() {
            let name = try XCTUnwrap(vector["name"] as? String)
            let kept = try XCTUnwrap(vector["kept"] as? [String: Any])
            let want = try XCTUnwrap(vector["lines"] as? [[String]]).map { KeptLine(label: $0[0], text: $0[1]) }
            // Built straight from the JSON: the tests' LoroValue.fromJSON reads an
            // NSNumber 1 as true, which the doc never does.
            var fields: [String: AnyHashable] = [:]
            for key in ["name", "server", "tool"] { fields[key] = kept[key] as? String }
            var input: [String: KeptValue] = [:]
            if case .object(let object) = kept["input"].flatMap({ KeptValue(json: $0) }) { input = object }
            let call = RenderToolCall(tag: kept["kind"] as? String ?? "", fields: fields, input: input)
            XCTAssertEqual(call.keptLines, want, name)
            if call.opensOntoKeptInput { checked += 1 }
        }
        XCTAssertGreaterThanOrEqual(checked, 20)
    }

    func testAKeptCallsChipNamesItsKeptDetail() throws {
        let call = try decoded(
            [
                "kind": "unknown", "name": "edit_file", "input": ["path": "/w/a.rs"],
            ] as [String: Any], id: "e")
        XCTAssertEqual(call.chipLabel, "Edit")
        XCTAssertEqual(call.chipDetail, "/w/a.rs")
        let memory = try decoded(
            [
                "kind": "unknown", "name": "mcp__cypher__memory",
                "input": ["command": "rename", "old_path": "/you/a.md", "new_path": "/you/b.md"],
            ] as [String: Any], id: "m")
        XCTAssertEqual(memory.chipLabel, "Renamed memory")
        XCTAssertEqual(memory.chipDetail, "a.md → b.md")
        let routine = try decoded(
            [
                "kind": "unknown", "name": "save_routine",
                "input": ["name": "Morning brief", "schedule": ["kind": "daily", "time": "08:30"]],
            ] as [String: Any], id: "r")
        XCTAssertEqual(routine.chipDetail, "Morning brief")
        XCTAssertEqual(routine.string("name"), "save_routine", "a kept `name` never shadows the tool's")
    }

    func testACallThatKeptNothingSaysSoCalmly() throws {
        let call = try decoded(["kind": "unknown", "name": "list_projects"] as [String: Any], id: "n")
        XCTAssertTrue(call.opensOntoKeptInput)
        XCTAssertEqual(call.keptLines, [])
        XCTAssertEqual(RenderToolCall.keptNoneLine, "No details kept for this call")
        // A script opens onto its code; typed calls name everything in the chip.
        XCTAssertFalse(
            try decoded(["kind": "unknown", "name": "codemode", "input": ["code": "1"]] as [String: Any], id: "s")
                .opensOntoKeptInput)
        XCTAssertFalse(try decoded(["kind": "exec", "command": "ls"] as [String: Any], id: "x").opensOntoKeptInput)
    }
}
