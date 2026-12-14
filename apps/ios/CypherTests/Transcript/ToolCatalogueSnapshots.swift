// Screenshots of the transcript's tool rows named by the tool catalogue
// (docs/development/tool-catalogue.md), for a reviewer to look at (not an
// assertion): the same calls as docs/development/tool-catalogue/seed-tools.py
// seeds on the desktop, decoded as the doc keeps them. Skipped unless the run
// sets `TEST_RUNNER_CYPHER_SNAPSHOT_DIR=<host folder>`.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class ToolCatalogueSnapshots: XCTestCase {
    private func snapshot<V: View>(_ view: V, size: CGSize, name: String) throws {
        guard let path = ProcessInfo.processInfo.environment["CYPHER_SNAPSHOT_DIR"], !path.isEmpty else {
            throw XCTSkip("set TEST_RUNNER_CYPHER_SNAPSHOT_DIR to write the screenshots")
        }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(origin: .zero, size: size)
        let host = UIHostingController(rootView: view.preferredColorScheme(.dark))
        window.rootViewController = host
        window.makeKeyAndVisible()
        RunLoop.main.run(until: Date().addingTimeInterval(1.0))
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        try XCTUnwrap(image.pngData()).write(to: URL(fileURLWithPath: path).appendingPathComponent("\(name).png"))
        window.isHidden = true
    }

    private func call(_ tag: String, _ fields: [String: AnyHashable]) -> RenderToolCall {
        RenderToolCall(tag: tag, fields: fields)
    }

    private func unknown(_ name: String, _ fields: [String: AnyHashable] = [:]) -> RenderToolCall {
        var all = fields
        all["name"] = name
        return RenderToolCall(tag: "unknown", fields: all)
    }

    private var first: [RenderToolCall] {
        [
            call("exec", ["command": "cargo test -p cypher-proto"]),
            call("readFile", ["path": "crates/proto/src/view/tool_chips.rs"]),
            call("editFile", ["path": "crates/proto/src/view/tool_chips.rs"]),
            call("writeFile", ["path": "protocol/vectors/tool-display-v1.json"]),
            call("glob", ["pattern": "**/*.swift"]),
            call("webSearch", ["query": "SF Symbols server rack"]),
            call("webFetch", ["url": "https://developer.apple.com/sf-symbols/"]),
            call(
                "todo",
                [
                    "items": [
                        ["text": "Read", "done": true] as [String: AnyHashable],
                        ["text": "Fix", "done": false] as [String: AnyHashable],
                    ] as [AnyHashable]
                ]),
            call("mcp", ["server": "github", "tool": "create_issue"]),
            unknown("codemode", ["code": "await tools.read({ path: 'a' }); await tools.bash({ command: 'ls' });"]),
            unknown("tool_search", ["query": "linear issues"]),
            unknown("subagent", ["agent": "planner"]),
            unknown("memory"),
            unknown("search_history"),
        ]
    }

    private var second: [RenderToolCall] {
        [
            "update_focus", "generate_image", "search_web", "edit_file", "read_url_content", "ask_question",
            "request_permission", "goal_complete", "send_message", "Artifact", "ArtifactComments", "list_resources",
            "finish", "mcp_cypher_brand_new_thing", "mcp__linear__list_issues", "some_custom_tool_v2",
        ].map { unknown($0) }
    }

    private func group(_ calls: [RenderToolCall], prefix: String) -> some View {
        ToolGroupView(
            tools: calls.enumerated().map {
                ToolItem(id: "\(prefix)\($0.offset)", call: $0.element, isError: false, resolved: true)
            },
            open: true, userToggled: true, openChips: [], toggleChip: { _ in }, toggle: {})
    }

    /// The header-repeat rule on an iPhone (docs/development/tool-kept-input.md):
    /// a 61-char Edit path and a 48-char Bash command the header cuts are
    /// repeated below it when open; a short path the header shows whole
    /// opens onto nothing (no chevron).
    func testAPhoneRowRepeatsWhatItsHeaderCuts() throws {
        let path = "/Users/someone/Developer/project/crates/proto/src/view/mod.rs"
        let command = "cargo test -p cypher-proto --lib view::tool_kept"
        let calls = [
            RenderToolCall(tag: "unknown", fields: ["name": "Edit"], input: ["path": .string(path)]),
            RenderToolCall(tag: "unknown", fields: ["name": "Edit"], input: ["path": .string("/w/a.rs")]),
            RenderToolCall(
                tag: "unknown", fields: ["name": "Bash"],
                input: ["command": .string(command), "description": .string("Run the kept-input tests")]),
        ]
        let view = ToolGroupView(
            tools: calls.enumerated().map {
                ToolItem(id: "h\($0.offset)", call: $0.element, isError: false, resolved: true)
            },
            open: true, userToggled: true, openChips: ["h0", "h1", "h2"], toggleChip: { _ in }, toggle: {})
        try snapshot(
            ScrollView { view.padding(.vertical, 60).padding(.horizontal, 16) }.background(Color(white: 0.09)),
            size: CGSize(width: 402, height: 520), name: "ios-header-cut-repeated")
    }

    func testToolRowsNamedByTheCatalogue() throws {
        let size = CGSize(width: 402, height: 1060)
        try snapshot(
            ScrollView { group(first, prefix: "a").padding(.vertical, 60).padding(.horizontal, 12) }
                .background(Color(white: 0.09)),
            size: size, name: "ios-typed-and-cypher-chips")
        try snapshot(
            ScrollView { group(second, prefix: "b").padding(.vertical, 60).padding(.horizontal, 12) }
                .background(Color(white: 0.09)),
            size: size, name: "ios-agy-claude-mcp-chips")
    }
}
