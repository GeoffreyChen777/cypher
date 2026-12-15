// Screenshots of typed tool rows opened onto their typed text (the read's
// whole path, a long command, a plan's items), light and dark, for a
// reviewer to look at (not an assertion). Skipped unless the run sets
// `TEST_RUNNER_CYPHER_SNAPSHOT_DIR=<host folder>`.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class TypedToolRowSnapshots: XCTestCase {
    func testTypedRowsOpen() throws {
        guard let path = ProcessInfo.processInfo.environment["CYPHER_SNAPSHOT_DIR"], !path.isEmpty else {
            throw XCTSkip("set TEST_RUNNER_CYPHER_SNAPSHOT_DIR to write the screenshots")
        }
        let dir = URL(fileURLWithPath: path)
        let todo: [AnyHashable] = [
            ["text": "Find the race", "done": true] as [String: AnyHashable],
            ["text": "Hold the cursor until the ack lands", "done": false] as [String: AnyHashable],
        ]
        let tools = [
            ToolItem(
                id: "r",
                call: RenderToolCall(
                    tag: "readFile",
                    fields: ["path": "/Users/someone/Developer/cypher/apps/ios/Cypher/Sync/RegistryClient.swift"]),
                isError: false, resolved: true),
            ToolItem(
                id: "x",
                call: RenderToolCall(
                    tag: "exec",
                    fields: [
                        "command":
                            "cargo test --locked -p cypher-sync registry_reconnect -- --nocapture --test-threads 1"
                    ]),
                isError: false, resolved: true),
            ToolItem(
                id: "t", call: RenderToolCall(tag: "todo", fields: ["items": todo]), isError: false, resolved: true),
        ]
        for scheme in [ColorScheme.light, .dark] {
            let view = VStack(alignment: .leading, spacing: 0) {
                ForEach(tools, id: \.id) { ToolChipRow(tool: $0, open: true) }
            }
            .padding(.horizontal, 16)
            .frame(width: 402, alignment: .topLeading)
            .frame(maxHeight: .infinity, alignment: .top)
            .background(Theme.bg)
            .preferredColorScheme(scheme)
            let hosted = try HostedWindow(view, frame: CGRect(x: 0, y: 0, width: 402, height: 420))
            RunLoop.main.run(until: Date().addingTimeInterval(0.8))
            let image = UIGraphicsImageRenderer(bounds: hosted.window.bounds).image { _ in
                hosted.window.drawHierarchy(in: hosted.window.bounds, afterScreenUpdates: true)
            }
            let file = dir.appendingPathComponent("typed-rows-\(scheme == .dark ? "dark" : "light").png")
            try XCTUnwrap(image.pngData()).write(to: file)
            hosted.close()
        }
    }
}
