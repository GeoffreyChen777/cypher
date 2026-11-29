// A native Claude chat's `/` menu lists its own `/fast` (cypher-ui
// `a_native_chats_fast_mode_is_an_agent_mode_with_its_state`): one row under
// Agent modes, badged with the host's reading, switched on the host with
// `SetChatFastMode`. A Pi chat keeps its plugin's `/fast`.

import XCTest

@testable import Cypher

@MainActor
final class NativeFastModeTests: XCTestCase {
    func testANativeChatsMenuListsItsOwnFastOnce() {
        let host = [SlashCommand(name: "fast", description: "Pi's"), SlashCommand(name: "compact")]
        let native = SlashMenu.withComposerCommands(host, permissions: false, fastMode: true)
        XCTAssertEqual(native.map(\.name), ["fast", "compact"])
        XCTAssertEqual(native.first, SlashMenu.fastCommand)
        // A Pi chat's list is the host's, its `/permissions` first.
        let pi = SlashMenu.withComposerCommands(host, permissions: true)
        XCTAssertEqual(pi.map(\.name), ["permissions", "fast", "compact"])
        XCTAssertEqual(pi[1].description, "Pi's")
        XCTAssertEqual(SlashMenu.placement(SlashMenu.fast).group, .agentModes)
    }

    func testTheBadgeShowsTheSwitchAtOnce() async {
        let modes = SlashModesCatalog()
        await modes.load(chatId: "c-native") { _ in PiSessionModes(fast: false) }
        XCTAssertEqual(SlashMenu.badge(for: SlashMenu.fast, facts: SlashFacts(modes: modes.modes))?.label, "Off")
        modes.noteFast(true, chatId: "c-native")
        XCTAssertEqual(SlashMenu.badge(for: SlashMenu.fast, facts: SlashFacts(modes: modes.modes))?.label, "On")
        // Another chat's reading is left alone.
        modes.noteFast(false, chatId: "c-other")
        XCTAssertEqual(modes.modes?.fast, true)
    }
}
