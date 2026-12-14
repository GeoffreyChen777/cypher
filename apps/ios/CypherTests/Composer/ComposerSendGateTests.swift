// Audit A5: an Antigravity chat whose host has permission control off can't
// start, so Send stays off on the phone as on the desktop (composer
// `send_blocked`); the control line above says why.

import XCTest

@testable import Cypher

final class ComposerSendGateTests: XCTestCase {
    func testARuntimeThatCantStartKeepsSendOff() {
        XCTAssertTrue(
            ComposerView.sendAllowed(
                canControl: true, runLive: false, hasModel: true, isSlashDraft: false, runtimeBlocked: false))
        XCTAssertFalse(
            ComposerView.sendAllowed(
                canControl: true, runLive: false, hasModel: true, isSlashDraft: false, runtimeBlocked: true))
        // A command can't start such a chat either.
        XCTAssertFalse(
            ComposerView.sendAllowed(
                canControl: true, runLive: false, hasModel: false, isSlashDraft: true, runtimeBlocked: true))
        XCTAssertFalse(
            ComposerView.sendAllowed(
                canControl: false, runLive: true, hasModel: true, isSlashDraft: false, runtimeBlocked: false))
    }
}
