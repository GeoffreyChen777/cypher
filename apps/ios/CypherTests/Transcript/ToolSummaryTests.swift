// The run summary on iOS counts permission outcomes by
// protocol/vectors/tool-summary-v1.json (cypher-proto `tool_summary_vectors`
// and cypher-ui `tool_summary_vectors_on_the_desktop_header` run the same
// cases): the app's copy equals the vector, and each case's calls give the
// case's line and structured icon-strip items.

import UIKit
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

    /// Every summary icon id (`groups[*].icon`, `icons.{thought,failed,fallback}`,
    /// `outcomes[*].icon`) exists in `tool-display-v1.json` and maps 1-to-1 to
    /// both desktop SVGs and real iOS SF Symbols so neither client renders
    /// duplicate glyphs in one header.
    func testSummaryIconsExistAndMapUniquely() {
        let catalogue = ToolCatalogue.shared
        let allIconIds = Set(catalogue.icons.map(\.id))
        var summaryIcons = catalogue.groups.map(\.icon)
        summaryIcons.append(ToolSummary.icons.thought)
        summaryIcons.append(ToolSummary.icons.failed)
        summaryIcons.append(ToolSummary.icons.fallback)
        summaryIcons.append(contentsOf: ToolSummary.outcomes.map(\.icon))

        var byDesktop: [String: String] = [:]
        var bySf: [String: String] = [:]
        for id in summaryIcons {
            XCTAssertTrue(allIconIds.contains(id), "summary icon \(id) is missing from tool-display-v1.json")
            let resolved = catalogue.icon(id)
            XCTAssertNotNil(
                UIImage(systemName: resolved.sfSymbol),
                "summary icon \(id): \(resolved.sfSymbol) is a real SF Symbol")
            if let prev = byDesktop[resolved.desktop] {
                XCTAssertEqual(prev, id, "summary icons \(prev) and \(id) collide on desktop SVG \(resolved.desktop)")
            } else {
                byDesktop[resolved.desktop] = id
            }
            if let prev = bySf[resolved.sfSymbol] {
                XCTAssertEqual(prev, id, "summary icons \(prev) and \(id) collide on SF Symbol \(resolved.sfSymbol)")
            } else {
                bySf[resolved.sfSymbol] = id
            }
        }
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
            let input = (call["input"] as? [String: Any] ?? [:]).compactMapValues { KeptValue(json: $0) }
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
        XCTAssertGreaterThanOrEqual(cases.count, 9)
        let catalogue = ToolCatalogue.shared
        let decoder = JSONDecoder()

        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let tools = try XCTUnwrap(item["tools"] as? [[String: Any]]).enumerated().map { ix, tool in
                let rawCall = try XCTUnwrap(tool["call"] as? [String: Any])
                let tag = rawCall["kind"] as? String ?? ""
                let input = (rawCall["input"] as? [String: Any] ?? [:]).compactMapValues { KeptValue(json: $0) }
                var fields: [String: AnyHashable] = [:]
                for (key, value) in rawCall where key != "kind" && key != "input" {
                    if let hashable = value as? AnyHashable {
                        fields[key] = hashable
                    }
                }
                var row = ToolItem(
                    id: "t\(ix)", call: RenderToolCall(tag: tag, fields: fields, input: input),
                    isError: tool["isError"] as? Bool ?? false, resolved: true)
                row.permission = (tool["outcome"] as? String)
                    .flatMap(ToolPermission.Outcome.init(rawValue:))
                    .map { ToolPermission(outcome: $0) }
                row.blockedFirst = tool["blockedFirst"] as? Bool ?? false
                return row
            }
            let thoughts = item["thoughts"] as? Int ?? 0
            XCTAssertEqual(
                toolGroupSummary(tools, thoughts: thoughts),
                item["summary"] as? String, name)

            let expectedData = try JSONSerialization.data(withJSONObject: try XCTUnwrap(item["items"]))
            let expectedItems = try decoder.decode([ToolSummaryItem].self, from: expectedData)
            let actualItems = toolGroupSummaryItems(tools, thoughts: thoughts)
            XCTAssertEqual(actualItems, expectedItems, "\(name): items")

            var seenIds: Set<String> = []
            var seenDesktops: Set<String> = []
            var seenSfs: Set<String> = []
            for summaryItem in actualItems {
                XCTAssertTrue(
                    seenIds.insert(summaryItem.icon).inserted,
                    "\(name): duplicate icon id \(summaryItem.icon)")
                let resolved = catalogue.icon(summaryItem.icon)
                XCTAssertTrue(
                    seenDesktops.insert(resolved.desktop).inserted,
                    "\(name): duplicate desktop SVG \(resolved.desktop)")
                XCTAssertTrue(
                    seenSfs.insert(resolved.sfSymbol).inserted,
                    "\(name): duplicate SF Symbol \(resolved.sfSymbol)")
            }
        }
    }

    func testEmptySummaryItemsFallsBackToToolsIcon() {
        XCTAssertEqual(toolGroupSummary([], thoughts: 0), "0 tools")
        XCTAssertEqual(
            toolGroupSummaryItems([], thoughts: 0),
            [ToolSummaryItem(kind: .group, icon: "tool", count: 0, label: "0 tools")])
    }

    @MainActor
    func testNarrowSummaryHeaderFoldsTrailingItemsIntoOverflow() {
        let items: [ToolSummaryItem] = [
            ToolSummaryItem(kind: .group, icon: "decision", count: 1, label: "Recorded a decision"),
            ToolSummaryItem(kind: .group, icon: "terminal", count: 7, label: "Ran 7 commands"),
            ToolSummaryItem(kind: .group, icon: "script", count: 6, label: "Ran 6 scripts"),
            ToolSummaryItem(kind: .group, icon: "edit", count: 1, label: "Edited 1 file"),
            ToolSummaryItem(kind: .group, icon: "file", count: 1, label: "Read 1 file"),
            ToolSummaryItem(kind: .group, icon: "search", count: 1, label: "Searched 1 time"),
            ToolSummaryItem(kind: .group, icon: "tasks", count: 1, label: "Updated tasks"),
            ToolSummaryItem(kind: .thought, icon: "thought", count: 15, label: "15 thoughts"),
            ToolSummaryItem(kind: .failed, icon: "failed", count: 1, label: "1 failed"),
            ToolSummaryItem(kind: .outside, icon: "outside", count: 1, label: "1 outside the sandbox"),
            ToolSummaryItem(kind: .blocked, icon: "blocked", count: 2, label: "2 blocked"),
        ]

        // Wide iPad / max content column fits every item.
        let wideWidth = TranscriptView.maxContentWidth - 26
        XCTAssertEqual(
            SummaryHeaderMetrics.fitCount(items, availableWidth: wideWidth),
            items.count)

        // Compact iPhone portrait width folds trailing items cleanly into `+N`.
        let portraitShown = SummaryHeaderMetrics.fitCount(items, availableWidth: 317)
        XCTAssertGreaterThanOrEqual(portraitShown, 4)
        XCTAssertLessThan(portraitShown, items.count)

        let narrowShown = SummaryHeaderMetrics.fitCount(items, availableWidth: 200)
        XCTAssertGreaterThanOrEqual(narrowShown, 1)
        XCTAssertLessThan(narrowShown, portraitShown)

        // Extremely narrow width still keeps the first item visible; empty stays 0.
        XCTAssertEqual(SummaryHeaderMetrics.fitCount(items, availableWidth: 40), 1)
        XCTAssertEqual(SummaryHeaderMetrics.fitCount([], availableWidth: 317), 0)

        // Separator appears only before the first status/permission badge.
        for ix in items.indices {
            XCTAssertEqual(
                SummaryHeaderMetrics.needsSeparator(in: items, at: ix),
                ix == 8,
                "separator at index \(ix)")
        }
    }
}
