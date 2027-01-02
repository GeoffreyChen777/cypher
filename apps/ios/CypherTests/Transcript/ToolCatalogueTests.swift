// The tool catalogue on iOS (protocol/vectors/tool-display-v1.json; cypher-proto
// `tool_display_vectors` and `humanised_names_never_show_underscores` check the
// same file): the app's copy equals the vector, every row resolves, every icon is
// a real SF Symbol, the fallback names are humanised exactly as on the desktop,
// and no label ever shows `_`.

import UIKit
import XCTest

@testable import Cypher

final class ToolCatalogueTests: XCTestCase {
    private let catalogue = ToolCatalogue.shared

    private func unknown(_ name: String, _ fields: [String: AnyHashable] = [:]) -> RenderToolCall {
        var all = fields
        all["name"] = name
        return RenderToolCall(tag: "unknown", fields: all)
    }

    func testTheAppsCopyIsTheVector() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/tool-display-v1.json")
        let vector = try String(contentsOf: url, encoding: .utf8)
        XCTAssertEqual(
            ToolCatalogueData.json, vector.trimmingCharacters(in: .newlines),
            "run scripts/gen-tool-catalogue-swift.sh after editing the vector")
    }

    func testEveryRowResolvesWithARealSymbol() {
        let icons = Set(catalogue.icons.map(\.id))
        let groups = Set(catalogue.groups.map(\.id))
        for icon in catalogue.icons {
            XCTAssertNotNil(UIImage(systemName: icon.sfSymbol), "\(icon.id): \(icon.sfSymbol) is an SF Symbol")
        }
        for row in catalogue.tools {
            XCTAssertTrue(icons.contains(row.icon), "\(row.key): \(row.icon)")
            XCTAssertTrue(groups.contains(row.group), "\(row.key): \(row.group)")
            XCTAssertFalse((row.label ?? "").contains("_"), row.key)
            if let kind = row.kind {
                let display = catalogue.display(tag: kind, name: nil, command: nil, mcpTool: "x", server: "s")
                XCTAssertEqual(display.row, row.key)
                continue
            }
            for name in row.names ?? [] {
                var fields: [String: AnyHashable] = [:]
                if let command = row.commands?.first { fields["command"] = command }
                for spelled in [
                    name, "mcp__cypher__\(name)", "mcp_cypher-antigravity_cypher_\(name)", "mcp_cypher_\(name)",
                ] {
                    let call = unknown(spelled, fields)
                    XCTAssertEqual(call.toolDisplay.row, row.key, spelled)
                    XCTAssertEqual(call.chipLabel, row.label, spelled)
                    XCTAssertEqual(call.chipSymbol, catalogue.icon(row.icon).sfSymbol, spelled)
                }
            }
        }
        var groupDesktops: [String: String] = [:]
        var groupSfSymbols: [String: String] = [:]
        for group in catalogue.groups {
            for text in [group.verb, group.one, group.many] {
                XCTAssertFalse(text.contains("_"), "\(group.id): \(text)")
            }
            XCTAssertTrue(icons.contains(group.icon), "\(group.id): group icon \(group.icon)")
            let resolved = catalogue.icon(group.icon)
            if let prev = groupDesktops[resolved.desktop] {
                XCTAssertEqual(
                    prev, group.icon,
                    "group icons \(prev) and \(group.icon) share desktop SVG \(resolved.desktop)")
            } else {
                groupDesktops[resolved.desktop] = group.icon
            }
            if let prev = groupSfSymbols[resolved.sfSymbol] {
                XCTAssertEqual(
                    prev, group.icon,
                    "group icons \(prev) and \(group.icon) share SF Symbol \(resolved.sfSymbol)")
            } else {
                groupSfSymbols[resolved.sfSymbol] = group.icon
            }
        }
    }

    func testFallbackCasesMatchTheDesktop() {
        for item in catalogue.fallback.cases {
            let call = unknown(item.name)
            XCTAssertEqual(call.chipLabel, item.label, item.name)
            XCTAssertEqual(call.chipDetail, item.detail, item.name)
            XCTAssertEqual(call.toolDisplay.icon, item.icon, item.name)
        }
    }

    /// Many synthetic names (the same generator as the Rust test): the
    /// label is never empty, never has `_`, never two spaces, and starts
    /// upper-case when it starts with a letter.
    func testHumanisedNamesNeverShowUnderscores() {
        let alphabet = Array("ab_C-.D1:/ _xYzÜé")
        var seed: UInt64 = 0x9e37_79b9_7f4a_7c15
        func next() -> UInt64 {
            seed ^= seed << 13
            seed ^= seed >> 7
            seed ^= seed << 17
            return seed
        }
        for prefix in [
            "", "mcp__", "mcp__srv__", "mcp_", "mcp_cypher-antigravity_cypher_", "mcp_cypher_", "mcp__cypher__",
        ] {
            for _ in 0..<2000 {
                let length = Int(next() % 24)
                let name = prefix + String((0..<length).map { _ in alphabet[Int(next() % UInt64(alphabet.count))] })
                for call in [
                    unknown(name), RenderToolCall(tag: "mcp", fields: ["server": "srv", "tool": name]),
                ] {
                    let label = call.chipLabel
                    XCTAssertFalse(label.isEmpty, name)
                    XCTAssertFalse(label.contains("_"), "\(name) -> \(label)")
                    XCTAssertFalse(label.contains("  "), "\(name) -> \(label)")
                    XCTAssertEqual(label.trimmingCharacters(in: .whitespaces), label, name)
                    if let first = label.first, first.isLetter { XCTAssertFalse(first.isLowercase, label) }
                }
            }
        }
    }

    func testSummariesUseTheCataloguesNouns() {
        func item(_ id: String, _ call: RenderToolCall) -> ToolItem {
            ToolItem(id: id, call: call, isError: false, resolved: true)
        }
        XCTAssertEqual(
            toolGroupSummary([
                item("a", RenderToolCall(tag: "exec", fields: ["command": "ls"])),
                item("b", unknown("codemode")),
                item("c", RenderToolCall(tag: "editFile", fields: ["path": "a.rs"])),
                item("d", RenderToolCall(tag: "editFile", fields: ["path": "a.rs"])),
                item("e", RenderToolCall(tag: "readFile", fields: ["path": "b.rs"])),
                item("f", unknown("memory")),
                item("g", unknown("subagent")),
                item("h", unknown("generate_image")),
                item("i", unknown("update_focus")),
                item("j", unknown("some_new_tool")),
            ]),
            "Ran 1 command, 1 script and 1 subagent · edited 1 file · read 1 file and memory"
                + " · generated 1 image · called 2 tools")
    }

    func testMcpAndTodoChips() {
        let mcp = RenderToolCall(tag: "mcp", fields: ["server": "github", "tool": "create_issue"])
        XCTAssertEqual(mcp.chipLabel, "Create issue")
        XCTAssertEqual(mcp.chipDetail, "github")
        XCTAssertEqual(mcp.chipSymbol, "server.rack")
        let todo = RenderToolCall(
            tag: "todo",
            fields: [
                "items": [
                    ["text": "Read", "done": true] as [String: AnyHashable],
                    ["text": "Fix", "done": false] as [String: AnyHashable],
                ] as [AnyHashable]
            ])
        XCTAssertEqual(todo.chipLabel, "Tasks")
        XCTAssertEqual(todo.chipDetail, "1/2 done")
        let waitCall = unknown(
            "mcp_cypher-antigravity_cypher_wait",
            ["label": "PR #186 CI", "command": "gh pr checks 186"])
        XCTAssertEqual(waitCall.chipLabel, "Wait")
        XCTAssertEqual(waitCall.chipDetail, "PR #186 CI")
        XCTAssertEqual(waitCall.chipSymbol, "hourglass")
        XCTAssertFalse(waitCall.chipDetailIsCode)
        XCTAssertTrue(waitCall.isWaitTool)
        XCTAssertEqual(
            RenderToolCall.parseWaitLiveProgress("Waiting · PR #186 CI · 1m 20s (check #8)\nbuild pending"),
            "1m 20s · check #8")
        XCTAssertEqual(
            RenderToolCall.parseWaitLiveProgress("Waiting · a · b · 12s (check #1)"),
            "12s · check #1")
        XCTAssertEqual(
            RenderToolCall.parseWaitLiveProgress("Waiting · Slurm job · 1h 5m 10s (check #40)"),
            "1h 5m 10s · check #40")
        XCTAssertEqual(
            RenderToolCall.parseWaitLiveProgress("Waiting · Cooldown · 15s / 30s"),
            "15s / 30s")
        XCTAssertNil(RenderToolCall.parseWaitLiveProgress("Waiting · Cooldown · 15s / secret"))
        XCTAssertNil(RenderToolCall.parseWaitLiveProgress("random stdout"))
        XCTAssertNil(RenderToolCall.parseWaitLiveProgress("Waiting · x · 12s (check #0)"))
        XCTAssertNil(RenderToolCall.parseWaitLiveProgress("Waiting · x · secret_token (check #2)"))

        var liveWait = waitCall
        liveWait.progress = "Waiting · PR #186 CI · 10s (check #1)\npending"
        let liveItem = ToolItem(id: "w1", call: liveWait, isError: false, resolved: false)
        XCTAssertEqual(liveItem.liveProgress, "10s · check #1")
        let doneItem = ToolItem(id: "w1", call: liveWait, isError: false, resolved: true)
        XCTAssertNil(doneItem.liveProgress)

        var liveWait2 = waitCall
        liveWait2.progress = "Waiting · PR #186 CI · 20s (check #2)\nrunning"
        let rowsFor = { (call: RenderToolCall, status: MessageStatus, resolved: Bool) -> [TranscriptRow] in
            let entry = MessageEntry.fixture(
                "m1",
                parts: [.tool(id: "w1", call: call, isError: false, resolved: resolved)],
                status: status)
            return buildRows([entry])
        }
        let rows1 = rowsFor(liveWait, .streaming, false)
        let rows2 = rowsFor(liveWait2, .streaming, false)
        XCTAssertNotEqual(rows1.first?.version, rows2.first?.version)
        let abortedRows = rowsFor(liveWait2, .aborted, false)
        if case .toolGroup(let tools, _) = abortedRows.first?.kind {
            XCTAssertNil(tools.first?.liveProgress)
        } else {
            XCTFail("expected toolGroup row")
        }
    }
}
