// The engine's command table on the phone (docs/design/commands.md §2):
// `SlashMenu.sections` over protocol/vectors/commands-v1.json `render` (the
// iOS cases; cypher-ui runs the desktop ones), the reply rows decoded by
// build 51's three-field `SlashCommand`, and what the composer does with a
// table row (choices from the row, greyed rows explain themselves).

import XCTest

@testable import Cypher

@MainActor
final class CommandsTableTests: XCTestCase {
    /// `SlashCommand` as iOS build 51 (main `ff27ee87`) decodes it.
    private struct ShippedSlashCommand: Decodable {
        var name: String
        var description: String?
        var inputHint: String?
    }

    private func vector() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/commands-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func reply(_ listing: String, in root: [String: Any]) throws -> Data {
        let listings = try XCTUnwrap(root["listings"] as? [[String: Any]])
        let found = try XCTUnwrap(listings.first { $0["name"] as? String == listing }, listing)
        return try JSONSerialization.data(withJSONObject: try XCTUnwrap(found["reply"]))
    }

    private func commands(_ listing: String, in root: [String: Any]) throws -> [SlashCommand] {
        try JSONDecoder().decode([SlashCommand].self, from: reply(listing, in: root))
    }

    func testRenderVectors() throws {
        let root = try vector()
        let cases = try XCTUnwrap(root["render"] as? [[String: Any]]).filter { $0["platform"] as? String == "ios" }
        XCTAssertGreaterThanOrEqual(cases.count, 4)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let rows = try commands(try XCTUnwrap(vector["listing"] as? String), in: root)
            XCTAssertTrue(SlashMenu.isTable(rows), name)
            let sections = SlashMenu.sections(
                rows, query: try XCTUnwrap(vector["query"] as? String), spaceId: vector["spaceId"] as? String)
            let got: [[String: Any]] = sections.map { section in
                [
                    "group": section.group.title,
                    "rows": section.commands.map { command -> [String: Any] in
                        [
                            "label": "/\(command.name)", "enabled": SlashMenu.enabled(command),
                            "detail": SlashMenu.detail(command) ?? "",
                        ]
                    },
                ]
            }
            let expect = try XCTUnwrap(vector["expect"] as? [[String: Any]])
            XCTAssertEqual(
                try JSONSerialization.data(withJSONObject: got, options: .sortedKeys),
                try JSONSerialization.data(withJSONObject: expect, options: .sortedKeys),
                "\(name): \(got)")
        }
    }

    /// Build 51 decodes every table row the same three values the current
    /// decoder reads.
    /// `/topic` (docs/design/workspace-segments.md §8.4) is greyed outside
    /// a workspace's own chat, saying where it works; typed, it is found.
    func testTopicIsGreyedOutsideAWorkspaceChat() throws {
        let root = try vector()
        for listing in ["table, Pi", "table, Claude", "table, Antigravity"] {
            let rows = try commands(listing, in: root)
            let topic = try XCTUnwrap(rows.first { $0.name == "topic" }, listing)
            XCTAssertFalse(SlashMenu.enabled(topic), listing)
            XCTAssertEqual(SlashMenu.detail(topic), "Starts a new topic in a workspace's own chat", listing)
            let typed = SlashMenu.sections(rows, query: "topi", spaceId: nil).flatMap(\.commands).map(\.name)
            XCTAssertTrue(typed.contains("topic"), listing)
        }
    }

    func testShippedDecoderReadsEveryTableRow() throws {
        let root = try vector()
        for listing in ["table, Pi", "table, Claude", "table, Antigravity", "table, Pi, your commands"] {
            let data = try reply(listing, in: root)
            let shipped = try JSONDecoder().decode([ShippedSlashCommand].self, from: data)
            let current = try JSONDecoder().decode([SlashCommand].self, from: data)
            XCTAssertEqual(shipped.count, current.count)
            for (old, new) in zip(shipped, current) {
                XCTAssertEqual(old.name, new.name)
                XCTAssertEqual(old.description, new.description)
                XCTAssertEqual(old.inputHint, new.inputHint)
            }
        }
    }

    /// An Antigravity chat's menu (docs/design/antigravity.md §Q6): agy's own
    /// `/compact` plus `/explain` and `/scripts` run on the driver, and the ones
    /// agy never runs are not listed (round 7, A18).
    func testAnAntigravityChatsMenu() throws {
        let root = try vector()
        let rows = try commands("table, Antigravity", in: root)
        XCTAssertTrue(SlashMenu.isTable(rows))
        for name in ["compact", "usage", "explain", "scripts"] {
            let row = try XCTUnwrap(rows.first { $0.name == name }, name)
            XCTAssertTrue(SlashMenu.enabled(row), name)
            XCTAssertNil(row.unavailable, name)
        }
        for name in ["fast", "export-html", "subagent-config"] {
            XCTAssertNil(rows.first { $0.name == name }, name)
        }
        XCTAssertNil(SlashMenu.level(in: "/fast ", commands: rows))
        XCTAssertEqual(SlashMenu.level(in: "/explain ", commands: rows), .choices(command: "explain", query: ""))
        XCTAssertEqual(SlashMenu.level(in: "/scripts ", commands: rows), .choices(command: "scripts", query: ""))
        XCTAssertEqual(SlashMenu.level(in: "/goal ", commands: rows), .choices(command: "goal", query: ""))
        // The table has its own `/permissions`; nothing is added.
        XCTAssertEqual(
            SlashMenu.withComposerCommands(rows, permissions: true, fastMode: false).map(\.name), rows.map(\.name))
        let cases = try XCTUnwrap(root["render"] as? [[String: Any]])
        XCTAssertTrue(
            cases.contains { $0["platform"] as? String == "ios" && $0["listing"] as? String == "table, Antigravity" })
    }

    /// One rule on every runtime (round 8): a command the vector's table marks
    /// `menu: false` for a runtime (one it never runs, e.g. Claude's
    /// `/export-html` and `/subagent-config`) is hidden, not greyed, and not
    /// found by typing; a greyed row is only one still to come.
    func testCommandsARuntimeNeverRunsAreHiddenOnEveryRuntime() throws {
        let root = try vector()
        let table = try XCTUnwrap(root["table"] as? [[String: Any]])
        var hidden = 0
        for (listing, runtime) in [("table, Pi", "pi"), ("table, Claude", "claude"), ("table, Antigravity", "agy")] {
            let rows = try commands(listing, in: root)
            for row in table {
                let name = try XCTUnwrap(row["name"] as? String)
                let cell = try XCTUnwrap((row["runtimes"] as? [String: Any])?[runtime] as? [String: Any])
                let listed = rows.first { $0.name == name }
                if cell["menu"] as? Bool == false {
                    hidden += 1
                    XCTAssertNil(listed, "/\(name) on \(runtime)")
                    let typed = SlashMenu.sections(rows, query: name, spaceId: nil).flatMap(\.commands)
                    XCTAssertFalse(typed.contains { $0.name == name }, "/\(name) typed on \(runtime)")
                } else if cell["class"] as? Int == 3, name != "topic" {
                    let row = try XCTUnwrap(listed, "/\(name) on \(runtime)")
                    XCTAssertFalse(SlashMenu.enabled(row), "/\(name) greyed on \(runtime)")
                }
            }
        }
        // agy: /fast, /export-html, /subagent-config; Claude: /export-html, /subagent-config, /usage; Pi: /usage.
        XCTAssertEqual(hidden, 7)
    }

    func testChoicesComeFromTheRowAndGreyedRowsOpenNone() throws {
        let rows = try commands("table, Claude", in: try vector())
        XCTAssertEqual(SlashMenu.choices(for: "fast", in: rows).map(\.value), ["on", "off"])
        XCTAssertEqual(
            SlashMenu.choices(for: "permissions", in: rows).map { $0.title ?? $0.value },
            ["Ask before edits", "Edit project", "Full access"])
        XCTAssertEqual(SlashMenu.level(in: "/fast ", commands: rows), .choices(command: "fast", query: ""))
        // `/explain` runs in Claude chats since commands step 5 (docs/design/commands.md
        // §1.2), so its choices open there.
        XCTAssertEqual(SlashMenu.level(in: "/explain ", commands: rows), .choices(command: "explain", query: ""))
        // A greyed row's choices never open.
        var greyed = rows
        let explain = try XCTUnwrap(greyed.firstIndex { $0.name == "explain" })
        greyed[explain].unavailable = "Not in this chat"
        XCTAssertNil(SlashMenu.level(in: "/explain ", commands: greyed))
        // An older host's list keeps the phone's copies (Pi's old `/fast`
        // takes no argument).
        XCTAssertEqual(SlashMenu.choices(for: "fast", in: [SlashCommand(name: "fast")]), [])
        // The table has its own `/permissions` and `/fast`: nothing is added.
        XCTAssertEqual(
            SlashMenu.withComposerCommands(rows, permissions: true, fastMode: true).map(\.name), rows.map(\.name))
        // Every glyph key the phone lists has a glyph.
        for row in rows where SlashMenu.group(of: row) != .settingsShortcuts {
            if row.name != "subagent-config" {
                XCTAssertNotNil(row.icon.flatMap(SlashMenu.icon(key:)), row.name)
            }
        }
    }

    /// Custom commands (docs/design/commands.md §5): the phone lists them
    /// under "Your commands" for the chat's project and picking one types
    /// `/name ` for its arguments (the host expands it when it is sent).
    func testCustomCommandsAreListedForTheChatsProjectAndTyped() throws {
        let rows = try commands("table, Pi, your commands", in: try vector())
        let mine = { (space: String?) in
            SlashMenu.sections(rows, query: "", spaceId: space)
                .first { $0.group == .yours }?.commands.map { "\($0.name)|\($0.spaceId ?? "")" }
        }
        XCTAssertEqual(mine(nil), ["perm|", "review|"])
        XCTAssertEqual(mine("space-1"), ["perm|", "review|space-1"])
        XCTAssertEqual(mine("space-2"), ["perm|", "review|", "ship|space-2"])
        // Typed: still only the chat's own.
        XCTAssertEqual(
            SlashMenu.sections(rows, query: "sh", spaceId: nil).flatMap(\.commands).filter(\.isCustom), [])
        let ship = try XCTUnwrap(rows.first { $0.name == "ship" })
        XCTAssertEqual(SlashMenu.accept(ship), "/ship ")
        XCTAssertNotNil(ship.icon.flatMap(SlashMenu.icon(key:)))
    }

    /// The menu names its chat, so the host can grey `/topic` outside a
    /// workspace's own chat and offer it inside one.
    func testTheListingNamesTheChat() {
        let params = WorkspaceStore.listCommandsParams(harness: "claude-code", chatId: "c-1")
        XCTAssertEqual(params["harness"] as? String, "claude-code")
        XCTAssertEqual(params["table"] as? Int, 1)
        XCTAssertEqual(params["chatId"] as? String, "c-1")
        XCTAssertNil(WorkspaceStore.listCommandsParams(harness: "pi", chatId: nil)["chatId"])
    }

    /// Opening the menu asks the host again with the kept list on screen; a
    /// failed ask keeps it.
    func testOpeningTheMenuRefreshesTheKeptList() async {
        let catalog = RemoteCommandCatalog()
        await catalog.load(deviceId: "d", harness: "pi") { _, _ in [SlashCommand(name: "goal")] }
        XCTAssertEqual(catalog.commands.map(\.name), ["goal"])
        await catalog.load(deviceId: "d", harness: "pi") { _, _ in [SlashCommand(name: "never")] }
        XCTAssertEqual(catalog.commands.map(\.name), ["goal"], "a plain load keeps the list")
        await catalog.load(deviceId: "d", harness: "pi", refresh: true) { _, _ in
            [SlashCommand(name: "goal"), SlashCommand(name: "review", kind: "custom")]
        }
        XCTAssertEqual(catalog.commands.map(\.name), ["goal", "review"])
        XCTAssertFalse(catalog.loading)
        struct Down: Error {}
        await catalog.load(deviceId: "d", harness: "pi", refresh: true) { _, _ in throw Down() }
        XCTAssertEqual(catalog.commands.map(\.name), ["goal", "review"])
        XCTAssertNil(catalog.error)
    }
}
