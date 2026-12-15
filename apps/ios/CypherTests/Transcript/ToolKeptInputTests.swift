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
            // What the expanded row shows at each header width class: the
            // lines the header does not already show whole (absent `shown`:
            // all of them). The phone uses `compact` until it has measured
            // its header; `desktop` checks the same rule at the other budget.
            let classes = ToolCatalogue.shared.kept.headerChars.keys.sorted()
            XCTAssertEqual(classes, [ToolCatalogue.Kept.compactHeader, ToolCatalogue.Kept.desktopHeader])
            let shownByClass = vector["shown"] as? [String: [[String]]]
            if let shownByClass { XCTAssertEqual(shownByClass.keys.sorted(), classes, "\(name): every class") }
            for widthClass in classes {
                let shown = shownByClass?[widthClass].map { $0.map { KeptLine(label: $0[0], text: $0[1]) } } ?? want
                let whole = call.headerWhole(widthClass: widthClass)
                XCTAssertEqual(call.shownLines(headerWhole: whole), shown, "\(name): shown at \(widthClass)")
                if call.tag == "unknown" || call.tag == "mcp", !call.isScript {
                    // A chip opens onto its lines, or onto the calm none line;
                    // not when its header already said everything it kept.
                    XCTAssertEqual(
                        call.opensOntoKeptInput(headerWhole: whole), want.isEmpty || !shown.isEmpty,
                        "\(name) at \(widthClass)")
                }
            }
            if call.opensOntoKeptInput(headerWhole: call.headerWhole(widthClass: ToolCatalogue.Kept.compactHeader)) {
                checked += 1
            }
        }
        XCTAssertGreaterThanOrEqual(checked, 20)
    }

    /// The owner's case: a path longer than an iPhone header can show but
    /// within the desktop's is repeated below the header on the phone, and
    /// only there; a header that cuts its detail never hides it.
    func testAPathThePhoneHeaderCutsIsRepeatedBelowIt() throws {
        let kept = ToolCatalogue.shared.kept
        let compact = kept.headerBudget(ToolCatalogue.Kept.compactHeader)
        let desktop = kept.headerBudget(ToolCatalogue.Kept.desktopHeader)
        XCTAssertLessThan(compact, desktop)
        let path = "/Users/someone/Developer/project/crates/proto/src/view/mod.rs"
        XCTAssertGreaterThan(path.count, compact)
        XCTAssertLessThanOrEqual(path.count, desktop)
        let edit = try decoded(
            ["kind": "unknown", "name": "Edit", "input": ["path": path]] as [String: Any], id: "ep")
        XCTAssertFalse(edit.headerWhole(widthClass: ToolCatalogue.Kept.compactHeader))
        XCTAssertTrue(edit.headerWhole(widthClass: ToolCatalogue.Kept.desktopHeader))
        XCTAssertEqual(edit.shownLines(headerWhole: false), [KeptLine(label: "Path", text: path)])
        XCTAssertTrue(edit.opensOntoKeptInput(headerWhole: false))
        XCTAssertEqual(edit.shownLines(headerWhole: true), [])
        XCTAssertFalse(edit.opensOntoKeptInput(headerWhole: true))
        // Each budget's boundary is exact.
        for chars in [compact, desktop] {
            let fits = "/" + String(repeating: "d", count: chars - 1)
            let cut = "/" + String(repeating: "d", count: chars)
            let fitsCall = try decoded(
                ["kind": "unknown", "name": "Edit", "input": ["path": fits]] as [String: Any], id: "f\(chars)")
            let cutCall = try decoded(
                ["kind": "unknown", "name": "Edit", "input": ["path": cut]] as [String: Any], id: "c\(chars)")
            XCTAssertTrue(fitsCall.headerWhole(chars: chars))
            XCTAssertFalse(cutCall.headerWhole(chars: chars))
        }
    }

    func testAnEditDoesNotRepeatItsHeadersPath() throws {
        let edit = try decoded(
            ["kind": "unknown", "name": "Edit", "input": ["path": "/w/a.rs"]] as [String: Any], id: "ed")
        XCTAssertEqual(edit.chipDetail, "/w/a.rs")
        XCTAssertEqual(edit.keptLines, [KeptLine(label: "Path", text: "/w/a.rs")])
        let whole = edit.headerWhole(widthClass: ToolCatalogue.Kept.compactHeader)
        XCTAssertTrue(whole)
        XCTAssertEqual(edit.shownLines(headerWhole: whole), [])
        XCTAssertFalse(edit.opensOntoKeptInput(headerWhole: whole), "the header already shows all it kept")
        // A path too long for any header to show whole stays in the expansion.
        let long = "/" + String(repeating: "d", count: ToolCatalogue.shared.kept.headerBudget("desktop"))
        let longEdit = try decoded(
            ["kind": "unknown", "name": "Edit", "input": ["path": long]] as [String: Any], id: "el")
        for widthClass in [ToolCatalogue.Kept.compactHeader, ToolCatalogue.Kept.desktopHeader] {
            let longWhole = longEdit.headerWhole(widthClass: widthClass)
            XCTAssertFalse(longWhole)
            XCTAssertEqual(longEdit.shownLines(headerWhole: longWhole), [KeptLine(label: "Path", text: long)])
            XCTAssertTrue(longEdit.opensOntoKeptInput(headerWhole: longWhole))
        }
    }

    func testAMessageToolShowsItsKeptMessage() throws {
        let send = try decoded(
            [
                "kind": "unknown", "name": "mcp__cypher__send_message",
                "input": ["to": "planner", "content": "Ship it", "wait": true],
            ] as [String: Any], id: "sm")
        XCTAssertEqual(send.chipDetail, "planner")
        XCTAssertEqual(
            send.shownLines(headerWhole: send.headerWhole(widthClass: ToolCatalogue.Kept.compactHeader)),
            [KeptLine(label: "Message", text: "Ship it"), KeptLine(label: "Waits for a reply", text: "yes")])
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

    /// A typed call's row opens onto its typed fields (the vector's `typed`,
    /// cypher-proto `typed_text_vectors`), decoded from a doc part as the
    /// phone reads it; it never opens onto the kept-input lines. Before,
    /// typed rows never expanded on the phone at all.
    func testTypedCallsOpenOntoTheirTypedText() throws {
        var typed = 0
        for vector in try cases() {
            let name = try XCTUnwrap(vector["name"] as? String)
            let kept = try XCTUnwrap(vector["kept"] as? [String: Any])
            let call = try decoded(kept, id: "t\(typed)")
            XCTAssertEqual(call.typedText, vector["typed"] as? String, name)
            guard let text = vector["typed"] as? String else { continue }
            typed += 1
            XCTAssertFalse(call.opensOntoKeptInput(headerWhole: false), name)
            // A header that cuts its detail (or shows something else, like a
            // plan's count) leaves the text to the expansion.
            XCTAssertEqual(call.opensOntoTypedText(headerWhole: false), !text.isEmpty, name)
        }
        XCTAssertGreaterThanOrEqual(typed, 10)
        // A short command the header shows whole: nothing to open onto.
        let short = try decoded(["kind": "exec", "command": "ls -la"] as [String: Any], id: "short")
        XCTAssertFalse(short.opensOntoTypedText(headerWhole: true))
        XCTAssertTrue(short.opensOntoTypedText(headerWhole: false))
        // A search's header names its pattern in its folder; a plan's says
        // how far it got, so its items are below it.
        let plan = try decoded(
            ["kind": "todo", "items": [["text": "Fix", "done": true], ["text": "Ship", "done": false]]]
                as [String: Any],
            id: "plan")
        XCTAssertEqual(plan.typedText, "[x] Fix\n[ ] Ship")
        XCTAssertTrue(plan.opensOntoTypedText(headerWhole: true))
        // A script stays a script.
        XCTAssertFalse(
            try decoded(["kind": "unknown", "name": "codemode", "input": ["code": "1"]] as [String: Any], id: "s2")
                .opensOntoTypedText(headerWhole: false))
    }

    func testACallThatKeptNothingSaysSoCalmly() throws {
        let call = try decoded(["kind": "unknown", "name": "list_projects"] as [String: Any], id: "n")
        XCTAssertTrue(call.opensOntoKeptInput(headerWhole: false))
        XCTAssertTrue(call.opensOntoKeptInput(headerWhole: true))
        XCTAssertEqual(call.keptLines, [])
        XCTAssertEqual(RenderToolCall.keptNoneLine, "No details kept for this call")
        // A script opens onto its code; typed calls name everything in the chip.
        XCTAssertFalse(
            try decoded(["kind": "unknown", "name": "codemode", "input": ["code": "1"]] as [String: Any], id: "s")
                .opensOntoKeptInput(headerWhole: false))
        XCTAssertFalse(
            try decoded(["kind": "exec", "command": "ls"] as [String: Any], id: "x")
                .opensOntoKeptInput(headerWhole: false))
    }
}
