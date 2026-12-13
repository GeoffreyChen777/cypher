// A tool row measures whether its header shows its detail whole (tool_kept.rs
// `header_whole`; docs/development/tool-kept-input.md, "header-repeat rule"):
// on an iPhone the header cuts a path the desktop shows whole, so the row
// repeats it below the header; on a wide screen it does not.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class ToolChipHeaderFitTests: XCTestCase {
    private final class Heard { var whole: Bool? }

    private static let path60 = "/Users/someone/Developer/project/crates/proto/src/view/mod.rs"

    private func edit(_ path: String) -> ToolItem {
        ToolItem(
            id: "e", call: RenderToolCall(tag: "unknown", fields: ["name": "Edit"], input: ["path": .string(path)]),
            isError: false, resolved: true)
    }

    /// The row's own answer in a window `screen` points wide, laid out with
    /// the transcript's 16 pt sides.
    private func measuredWhole(_ tool: ToolItem, screen: CGFloat) throws -> Bool {
        let heard = Heard()
        let hosted = try HostedWindow(
            ToolChipRow(tool: tool, onHeaderMeasured: { heard.whole = $0 })
                .padding(.horizontal, 16)
                .frame(width: screen, alignment: .leading),
            frame: CGRect(x: 0, y: 0, width: screen, height: 120))
        defer { hosted.close() }
        let deadline = Date().addingTimeInterval(10)
        while heard.whole == nil && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
        // Let a chevron the answer adds (or takes away) lay out once more.
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        return try XCTUnwrap(heard.whole, "the row measured its header")
    }

    func testAPhoneHeaderCutsAPathTheDesktopShowsWhole() throws {
        XCTAssertLessThanOrEqual(
            Self.path60.count, ToolCatalogue.shared.kept.headerBudget(ToolCatalogue.Kept.desktopHeader))
        for screen in [393, 402, 440] as [CGFloat] {
            XCTAssertFalse(try measuredWhole(edit(Self.path60), screen: screen), "\(screen) pt: cut")
            XCTAssertTrue(try measuredWhole(edit("/w/a.rs"), screen: screen), "\(screen) pt: short path whole")
        }
        // A wide (iPad) window shows the same path whole.
        XCTAssertTrue(try measuredWhole(edit(Self.path60), screen: 1024))
    }

    /// The phone's budget (`kept.headerChars.compact`, used only before the
    /// row has measured) is no more than an iPhone header really shows of a
    /// path, so before its first layout the row never hides a value its
    /// header then cuts. Also reports what the header really holds.
    func testTheCompactBudgetIsWithinWhatAPhoneHeaderShows() throws {
        let compact = ToolCatalogue.shared.kept.headerBudget(ToolCatalogue.Kept.compactHeader)
        let source = "/Users/someone/Developer/project/crates/proto/src/view/tool_kept/tests.rs"
        for screen in [393, 402] as [CGFloat] {
            var holds = compact - 1
            for chars in compact...60 {
                guard try measuredWhole(edit(String(source.prefix(chars))), screen: screen) else { break }
                holds = chars
            }
            print("ToolChipHeaderFit: a \(screen) pt iPhone's Edit header shows \(holds) chars of a path whole")
            XCTAssertGreaterThanOrEqual(holds, compact, "\(screen) pt")
        }
    }
}
