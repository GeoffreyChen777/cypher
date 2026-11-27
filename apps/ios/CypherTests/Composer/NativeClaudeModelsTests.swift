// A Claude-runtime chat's models on the shared vectors in
// protocol/vectors/native-claude-models-v1.json (cypher-ui
// `native_claude_model_vectors` in crates/ui/src/pickers/tests.rs runs the
// same file): its picker offers the Pi catalog's Claude-subscription rows,
// grouped as "Claude subscription", and its chip shows its Pi twin's name
// and effort. The vector's native chat row decodes through the live store.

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
            if let offered = expect["offered"] as? [String] {
                XCTAssertEqual(
                    models.map { HarnessCatalog.configModelId($0.id, harness: harness) }, offered,
                    "\(name): offered")
                XCTAssertEqual(
                    HarnessCatalog.providerGroups(models).map(\.id), [expect["provider"] as? String ?? ""],
                    "\(name): one group")
                // One group, so ModelPickerSheet heads its card with the
                // group's name (cypher-ui heads the plain list the same way).
                let names = try XCTUnwrap(root["providerNames"] as? [String: String])
                XCTAssertEqual(
                    HarnessCatalog.providerGroups(models).map(\.name),
                    [names[expect["provider"] as? String ?? ""] ?? ""], "\(name): its heading")
            }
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
