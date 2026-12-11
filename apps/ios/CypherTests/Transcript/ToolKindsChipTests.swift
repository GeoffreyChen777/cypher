// The tool chips of protocol/vectors/tool-kinds-v1.json's Claude and agy rows
// (cypher-ui `tool_kinds_chip_vectors` in crates/ui/src/transcript/tests.rs
// runs the same file): each call, read from a doc tool part as SessionStore
// reads it, shows the chip of its Pi twin; a Claude-only tool shows its own
// kind's chip, an unknown one its tool catalogue row's (tool-display-v1.json).

import Loro
import XCTest

@testable import Cypher

final class ToolKindsChipTests: XCTestCase {
    private struct NoToolPart: Error {}

    private struct Chip: Equatable {
        let label: String
        let detail: String
        let symbol: String
    }

    /// The call of a doc tool part whose `call` is `expect`.
    private func chip(_ expect: Any, id: String) throws -> Chip {
        let json: [String: Any] = [
            "messages": [
                [
                    "id": "a-\(id)", "role": "assistant", "status": "complete", "createdAt": 1,
                    "parts": [["id": id, "kind": "tool", "call": expect, "isError": false]],
                ]
            ]
        ]
        let root = try XCTUnwrap(LoroValue.fromJSON(json).mapValue)
        let entries = SessionStore.decodeEntries(root: root)
        guard case .tool(_, let call, _, _) = try XCTUnwrap(entries.first?.parts.first) else {
            throw NoToolPart()
        }
        return Chip(label: call.chipLabel, detail: call.chipDetail, symbol: call.chipSymbol)
    }

    func testClaudeToolsShowTheirPiTwinsChips() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-kinds-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        var claude = 0
        var twinned = 0
        for (ix, vector) in cases.enumerated() where vector["runtime"] as? String == "claude" {
            claude += 1
            let name = try XCTUnwrap(vector["name"] as? String)
            XCTAssertTrue(vector.keys.contains("piTwin"), "\(name): names its piTwin")
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any])
            let mine = try chip(expect, id: "c\(ix)")
            if let twinName = vector["piTwin"] as? String {
                twinned += 1
                let twin = try XCTUnwrap(cases.first { $0["name"] as? String == twinName }, "\(name): no \(twinName)")
                XCTAssertEqual(twin["runtime"] as? String, "pi", "\(name): the twin is a Pi row")
                XCTAssertEqual(mine, try chip(try XCTUnwrap(twin["expect"]), id: "p\(ix)"), name)
            } else if expect["kind"] as? String == "unknown" {
                try assertCatalogueChip(
                    mine, name: name, tool: try XCTUnwrap(expect["name"] as? String),
                    input: expect["input"], spelled: vector["tool"] as? String ?? "")
            } else {
                XCTAssertNotEqual(mine.label, "Tool", "\(name): its own kind's chip")
            }
        }
        XCTAssertGreaterThanOrEqual(claude, 27)
        XCTAssertGreaterThanOrEqual(twinned, 15)
    }

    /// Antigravity's tools (`runtime: "agy"` rows, docs/design/antigravity.md
    /// §3): a call with a Pi row of the same ToolCall shows that row's chip;
    /// an agy tool with no kind shows the generic chip with its name.
    func testAgyToolsShowTheirChips() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-kinds-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        let canonical = { (value: Any) throws -> Data in
            try JSONSerialization.data(withJSONObject: value, options: .sortedKeys)
        }
        var agy = 0
        var twinned = 0
        for (ix, vector) in cases.enumerated() where vector["runtime"] as? String == "agy" {
            agy += 1
            let name = try XCTUnwrap(vector["name"] as? String)
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any])
            let mine = try chip(expect, id: "g\(ix)")
            let want = try canonical(expect)
            let twin = try cases.first { row in
                guard row["runtime"] as? String == "pi", let other = row["expect"] else { return false }
                return try canonical(other) == want
            }
            if let twin {
                twinned += 1
                XCTAssertEqual(mine, try chip(try XCTUnwrap(twin["expect"]), id: "t\(ix)"), name)
            } else if expect["kind"] as? String == "unknown" {
                try assertCatalogueChip(
                    mine, name: name, tool: try XCTUnwrap(expect["name"] as? String),
                    input: expect["input"], spelled: vector["tool"] as? String ?? "")
            } else {
                XCTAssertNotEqual(mine.label, "Tool", "\(name): its own kind's chip")
            }
        }
        XCTAssertGreaterThanOrEqual(agy, 11)
        XCTAssertGreaterThanOrEqual(twinned, 1)
    }

    /// An `unknown` call's chip is its tool catalogue row's label and icon
    /// (protocol/vectors/tool-display-v1.json): never the raw name, never `_`.
    /// A runtime's own tool (not an `mcp_` example) must have a row: the
    /// catalogue is the inventory of what a transcript can show.
    private func assertCatalogueChip(
        _ mine: Chip, name: String, tool: String, input: Any?, spelled: String
    ) throws {
        // The call's input names its row too (a memory call by its command).
        var kept: [String: KeptValue] = [:]
        if case .object(let object) = input.flatMap({ KeptValue(json: $0) }) { kept = object }
        let call = RenderToolCall(tag: "unknown", fields: ["name": tool], input: kept)
        XCTAssertTrue(call.toolDisplay.row != nil || spelled.hasPrefix("mcp_"), "\(name): \(tool) has a catalogue row")
        XCTAssertEqual(mine.label, call.toolDisplay.label, name)
        XCTAssertEqual(mine.symbol, ToolCatalogue.shared.icon(call.toolDisplay.icon).sfSymbol, name)
        XCTAssertFalse(mine.label.contains("_") || mine.label.isEmpty || mine.label == "Tool", "\(name): \(mine.label)")
    }

    /// Rows that name their chip read so (cypher-ui `tool_kinds_chip_vectors`
    /// checks the same rows).
    func testRowsThatNameTheirChipReadSo() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-kinds-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        var named = 0
        for (ix, vector) in cases.enumerated() {
            guard let want = vector["chip"] as? [String: Any] else { continue }
            named += 1
            let name = try XCTUnwrap(vector["name"] as? String)
            let mine = try chip(try XCTUnwrap(vector["expect"]), id: "n\(ix)")
            XCTAssertEqual(mine.label, want["label"] as? String, name)
            XCTAssertEqual(mine.detail, want["detail"] as? String, name)
        }
        XCTAssertGreaterThanOrEqual(named, 4)
    }
}
