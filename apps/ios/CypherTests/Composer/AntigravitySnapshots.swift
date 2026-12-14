// Screenshots of the Antigravity picker states from fixture data, for a
// reviewer to look at (not an assertion). Skipped unless the run sets
// `TEST_RUNNER_CYPHER_SNAPSHOT_DIR=<host folder>`; the simulator writes the
// PNGs straight into that folder.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class AntigravitySnapshots: XCTestCase {
    private func folder() throws -> URL {
        guard let path = ProcessInfo.processInfo.environment["CYPHER_SNAPSHOT_DIR"], !path.isEmpty else {
            throw XCTSkip("set TEST_RUNNER_CYPHER_SNAPSHOT_DIR to write the screenshots")
        }
        return URL(fileURLWithPath: path)
    }

    private let pi = [
        ModelInfo(
            id: "anthropic/claude-opus-5-5", label: "Claude Opus 5.5", description: "anthropic · 1M context",
            reasoningLevels: ["low", "medium", "high", "xhigh"]),
        ModelInfo(
            id: "openai-codex/gpt-6.1-sol", label: "GPT-6.1 Sol", description: "openai-codex · 400k context",
            reasoningLevels: ["low", "medium", "high", "xhigh"]),
    ]

    private var agy: [ModelInfo] {
        HarnessCatalog.antigravityRows([
            ModelInfo(
                id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", description: "Antigravity · free-tier",
                reasoningLevels: ["low", "medium", "high", "xhigh"])
        ])
    }

    private func snapshot<V: View>(_ view: V, size: CGSize, name: String) throws {
        let dir = try folder()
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
        try XCTUnwrap(image.pngData()).write(to: dir.appendingPathComponent("\(name).png"))
        window.isHidden = true
    }

    /// The picker on an Antigravity chat: the provider rail has its group,
    /// agy's levels in the thinking bar.
    func testPickerWithTheAntigravityGroup() throws {
        try snapshot(
            ModelPickerSheet(
                models: pi + agy, modelId: "antigravity/gemini-4-hydrogen", reasoning: "medium",
                onRefresh: {}, onSelect: { _, _ in }),
            size: CGSize(width: 402, height: 874), name: "agy-picker-group")
    }

    /// A signed-out host: no group, the read-only note.
    func testPickerWithTheSignInNote() throws {
        try snapshot(
            ModelPickerSheet(
                models: pi, modelId: "anthropic/claude-opus-5-5", reasoning: "high", onRefresh: {},
                antigravityNote: "Sign in on the desktop", onSelect: { _, _ in }),
            size: CGSize(width: 402, height: 874), name: "agy-picker-sign-in-note")
    }

    /// The composer's chip on an Antigravity chat.
    func testTheModelChip() throws {
        try snapshot(
            HStack {
                ModelChip(model: agy.first, reasoning: "medium") {}
                Spacer()
            }
            .padding()
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(Theme.bg),
            size: CGSize(width: 402, height: 120), name: "agy-model-chip")
    }
}
