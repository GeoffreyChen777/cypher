// A Claude-runtime chat's models on the shared vectors in
// protocol/vectors/native-claude-models-v1.json (cypher-ui
// `native_claude_model_vectors` in crates/ui/src/pickers/tests.rs runs the
// same file): its picker offers every model the host offers (its own are
// the Claude-subscription rows, grouped as "Claude subscription"; any other
// moves it to Pi), and its chip shows its Pi twin's name and effort. The vector's native chat row decodes through the live store.

import XCTest

@testable import Cypher

@MainActor
final class NativeClaudeModelsTests: XCTestCase {
    private func vectors() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent(
            "protocol/vectors/native-claude-models-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testSharedVectors() throws {
        let root = try vectors()
        let piModels = try XCTUnwrap(root["piModels"] as? [[String: Any]]).map { row in
            ModelInfo(
                id: row["id"] as? String ?? "", label: row["label"] as? String ?? "",
                description: row["description"] as? String,
                reasoningLevels: row["reasoningLevels"] as? [String] ?? [])
        }
        for (provider, name) in try XCTUnwrap(root["providerNames"] as? [String: String]) {
            XCTAssertEqual(HarnessCatalog.providerName(provider), name, provider)
        }
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 6)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let chat = try XCTUnwrap(vector["chat"] as? [String: Any])
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any])
            let harness = try XCTUnwrap(chat["harness"] as? String)
            let configured = chat["model"] as? String
            // As ComposerView resolves its chip.
            let models = HarnessCatalog.chatModels(piModels, harness: harness)
            let id = HarnessCatalog.catalogModelId(configured, harness: harness)
            let current = models.first { $0.id == id }
            XCTAssertEqual(current?.label ?? configured, expect["label"] as? String, "\(name): label")
            XCTAssertEqual(
                HarnessCatalog.providerId(of: current?.id ?? id ?? ""), expect["provider"] as? String,
                "\(name): provider")
            XCTAssertEqual(
                current?.reasoningLevels ?? [], expect["reasoningLevels"] as? [String], "\(name): ladder")
            XCTAssertEqual(
                HarnessCatalog.chipReasoning(for: current, chosen: chat["reasoning"] as? String),
                expect["effort"] as? String, "\(name): effort chip")
            if let offered = expect["offered"] as? [[String: String]] {
                // Every model the host offers, as a pick of each writes the
                // chat's row (cypher-ui walks its groups the same way).
                let picks = models.map { model -> [String: String] in
                    let pick = HarnessCatalog.configPick(model.id, harness: harness)
                    return ["harness": pick.harness, "model": pick.model]
                }
                XCTAssertEqual(picks, offered, "\(name): offered")
                XCTAssertEqual(
                    HarnessCatalog.providerGroups(models).map(\.id), expect["groups"] as? [String] ?? [],
                    "\(name): groups")
                let names = try XCTUnwrap(root["providerNames"] as? [String: String])
                for group in HarnessCatalog.providerGroups(models) where names[group.id] != nil {
                    XCTAssertEqual(group.name, names[group.id], "\(name): \(group.id)'s name")
                }
            }
        }
    }

    /// `picks`: what a pick of each catalog row writes to a committed chat
    /// (cypher-ui `chat_pick_vectors`). A native chat's Pi model moves it to Pi.
    func testPickVectors() throws {
        let picks = try XCTUnwrap(vectors()["picks"] as? [String: Any])
        let cases = try XCTUnwrap(picks["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let pick = HarnessCatalog.configPick(
                try XCTUnwrap(vector["row"] as? String), harness: try XCTUnwrap(vector["chat"] as? String))
            XCTAssertEqual(
                ["harness": pick.harness, "model": pick.model], vector["writes"] as? [String: String], name)
        }
    }

    /// A pick writes the chat row's own id back: the Claude Code id for a
    /// `claude-code` chat, the catalog id for a Pi one.
    func testPicksWriteTheRowsOwnIds() {
        XCTAssertEqual(
            HarnessCatalog.configModelId("claude-bridge/claude-fable-5-2", harness: "claude-code"),
            "claude-fable-5-2")
        XCTAssertEqual(
            HarnessCatalog.configModelId("claude-bridge/claude-fable-5-2", harness: "pi"),
            "claude-bridge/claude-fable-5-2")
        XCTAssertEqual(
            HarnessCatalog.catalogModelId("claude-fable-5-2", harness: "claude-code"),
            "claude-bridge/claude-fable-5-2")
        XCTAssertEqual(HarnessCatalog.catalogModelId("openai/gpt-5", harness: "pi"), "openai/gpt-5")
        XCTAssertNil(HarnessCatalog.catalogModelId(nil, harness: "claude-code"))
    }

    /// The host's row of a native chat projects through the live store: a
    /// `claude-code` chat, its model and effort, and the marker.
    func testTheNativeChatRowDecodes() throws {
        let row = try XCTUnwrap(vectors()["nativeChatRow"] as? [String: Any])
        let json = String(decoding: try JSONSerialization.data(withJSONObject: row), as: UTF8.self)
        guard case .object(let fields) = try jsonFixture(json) else { return XCTFail("not an object") }
        let doc = RegistryDoc(deviceId: "ios-test")
        doc.write(kind: "chats", id: "c-native", op: .upsert, set: fields)
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Test")
        let store = WorkspaceStore(config: config, initialDocument: doc)
        let chat = try XCTUnwrap(store.chat(id: "c-native"))
        XCTAssertTrue(chat.isClaudeNative)
        XCTAssertEqual(chat.config?.harness, "claude-code")
        XCTAssertEqual(chat.config?.model, "claude-opus-5-5")
        XCTAssertEqual(chat.config?.reasoning, "xhigh")
        XCTAssertEqual(chat.title, "Native chat")
    }
}
