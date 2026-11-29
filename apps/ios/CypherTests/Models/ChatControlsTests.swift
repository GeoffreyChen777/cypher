// Which chats the phone may drive, on the shared vectors in
// protocol/vectors/chat-controls-v1.json (cypher-proto `chat_controls` and
// cypher-ui `chat_controls_fork_vectors` run the same file): a Pi chat and a
// native Claude chat take sends, steers, Stop, answers, model and effort
// picks and comments; a legacy chat stays read-only. Each row projects
// through the live store, as the composer and session screen read it.

import XCTest

@testable import Cypher

@MainActor
final class ChatControlsTests: XCTestCase {
    private func vectors() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/chat-controls-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    /// The host's row of a case, read back through the store.
    private func chat(_ row: [String: Any]) throws -> Chat {
        let json = String(decoding: try JSONSerialization.data(withJSONObject: row), as: UTF8.self)
        guard case .object(let fields) = try jsonFixture(json) else {
            throw XCTSkip("not an object")
        }
        let doc = RegistryDoc(deviceId: "ios-test")
        let id = try XCTUnwrap(row["id"] as? String)
        doc.write(kind: "chats", id: id, op: .upsert, set: fields)
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Test")
        let store = WorkspaceStore(config: config, initialDocument: doc)
        return try XCTUnwrap(store.chat(id: id))
    }

    func testSharedVectors() throws {
        let root = try vectors()
        let base = try XCTUnwrap(root["baseRow"] as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 9)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let expect = try XCTUnwrap(vector["expect"] as? [String: Bool])
            var row = base
            if let harness = vector["harness"] as? String {
                var config = try XCTUnwrap(base["config"] as? [String: Any])
                config["harness"] = harness
                row["config"] = config
            } else {
                row.removeValue(forKey: "config")
            }
            if let runtime = vector["runtime"] as? String {
                row["runtime"] = runtime
            }
            let chat = try chat(row)
            XCTAssertEqual(chat.isControllable, expect["control"], "\(name): control")
            XCTAssertEqual(chat.isForkable, expect["fork"], "\(name): fork")
            XCTAssertEqual(chat.isCompactable, expect["compact"], "\(name): compact")
        }
    }

    /// docs/design/runtimes.md §15.12: a native chat's host lists Claude
    /// Code's `/compact` (the vector's `nativeCommands`, cypher-harness
    /// `ClaudeHarness::commands`), and the phone's `/` menu shows it under
    /// Conversation beside the chat's own `/fast`, as cypher-ui's
    /// `a_native_chats_menu_offers_its_hosts_compact` does. Since §15.16 the
    /// host lists the subagents' commands too (the driver answers them), shown
    /// as a Pi chat's: `orchestrate` among the modes, `subagent-status` under
    /// Subagents, the others found by name. Since commands step 5 it lists
    /// `/explain` and `/scripts` (the driver runs them, docs/design/commands.md
    /// §1.2), placed as a Pi chat's.
    func testANativeChatsMenuOffersItsHostsCompact() throws {
        let root = try vectors()
        let rows = try XCTUnwrap(root["nativeCommands"] as? [[String: Any]])
        let host = try JSONDecoder().decode(
            [SlashCommand].self, from: JSONSerialization.data(withJSONObject: rows))
        XCTAssertEqual(
            host.map(\.name),
            ["compact", "explain", "scripts", "orchestrate", "subagents", "subagent-retry", "subagent-status"])
        let listed = SlashMenu.withComposerCommands(host, permissions: false, fastMode: true)
        XCTAssertEqual(
            listed.map(\.name),
            ["fast", "compact", "explain", "scripts", "orchestrate", "subagents", "subagent-retry", "subagent-status"])
        let sections = SlashMenu.sections(listed, query: "")
        let conversation = try XCTUnwrap(sections.first { $0.group == .conversation })
        XCTAssertEqual(conversation.commands.map(\.name), ["compact", "explain"])
        XCTAssertEqual(
            sections.first { $0.group == .agentModes }?.commands.map(\.name), ["fast", "scripts", "orchestrate"])
        XCTAssertEqual(sections.first { $0.group == .subagents }?.commands.map(\.name), ["subagent-status"])
        XCTAssertEqual(SlashMenu.sections(listed, query: "comp").first?.commands.map(\.name), ["compact"])
        XCTAssertEqual(
            SlashMenu.sections(listed, query: "subagent").first?.commands.map(\.name),
            ["subagents", "subagent-retry", "subagent-status"])
        XCTAssertEqual(SlashMenu.choiceRows(command: "orchestrate", query: "").map(\.value), ["on", "off", "status"])
    }

    /// A native chat's status row checks its model under the chat's own id:
    /// the catalog lists `claude-bridge/<id>`, the row names `<id>`.
    func testANativeChatsModelIsFoundInThePiCatalog() {
        let catalog = ["claude-bridge/claude-opus-5-5", "anthropic/claude-haiku-5-5"].map {
            ModelInfo(id: $0, label: $0, description: nil, reasoningLevels: [])
        }
        XCTAssertTrue(HarnessCatalog.chatModelAvailable(catalog, model: "claude-opus-5-5", harness: "claude-code"))
        XCTAssertFalse(HarnessCatalog.chatModelAvailable(catalog, model: "claude-haiku-5-5", harness: "claude-code"))
        XCTAssertTrue(HarnessCatalog.chatModelAvailable(catalog, model: "anthropic/claude-haiku-5-5", harness: "pi"))
        XCTAssertFalse(HarnessCatalog.chatModelAvailable(catalog, model: nil, harness: "pi"))
    }

    /// The `/` menu asks the host for the chat's own harness's commands
    /// (composer/slash.rs): a native chat's are not Pi's, and switching
    /// harness on the same device loads again.
    func testTheCommandListIsTheChatsHarnesss() async {
        let catalog = RemoteCommandCatalog()
        var asked: [String] = []
        let fetch: (String, String) async throws -> [SlashCommand] = { device, harness in
            asked.append("\(device)/\(harness)")
            return [SlashCommand(name: harness == "pi" ? "goal" : "compact", description: "", inputHint: nil)]
        }
        await catalog.load(deviceId: "mac-1", harness: "claude-code", fetch: fetch)
        XCTAssertEqual(catalog.harness, "claude-code")
        XCTAssertEqual(catalog.commands.map(\.name), ["compact"])
        await catalog.load(deviceId: "mac-1", harness: "claude-code", fetch: fetch)
        await catalog.load(deviceId: "mac-1", harness: "pi", fetch: fetch)
        XCTAssertEqual(asked, ["mac-1/claude-code", "mac-1/pi"])
        XCTAssertEqual(catalog.commands.map(\.name), ["goal"])
    }
}
