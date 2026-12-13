// Settings → Antigravity on the phone reads the host's AgyStatus the way the
// desktop's Agents → Antigravity block does (crates/ui/src/settings/
// antigravity.rs `the_hosts_status_reads_as_three_lines`, same cases).

import XCTest

@testable import Cypher

final class AntigravitySettingsTests: XCTestCase {
    /// The desktop test's base status with `json`'s keys (a fragment
    /// starting with ", ") laid over it.
    private func status(_ json: String) throws -> AntigravityStatus {
        var base: [String: Any] = [
            "enabled": true, "installed": true, "supported": true, "version": "1.5.25",
            "agyPath": "/opt/homebrew/bin/agy", "plugin": "missing",
        ]
        let fragment = "{" + json.drop(while: { $0 == "," || $0 == " " }) + "}"
        let over = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(fragment.utf8)) as? [String: Any])
        base.merge(over) { _, new in new }
        let data = try JSONSerialization.data(withJSONObject: base)
        return try JSONDecoder().decode(AntigravityStatus.self, from: data)
    }

    func testTheHostsStatusReadsAsTheDesktopsLines() throws {
        var s = try status("")
        XCTAssertEqual(s.installLine, "1.5.25 · /opt/homebrew/bin/agy")
        XCTAssertEqual(s.pluginLine, "Not connected")
        XCTAssertEqual(s.accountLine, "Not checked")
        s = try status(#", "signedIn": true, "tier": "free-tier", "plugin": "connected""#)
        XCTAssertEqual(s.accountLine, "Signed in · free-tier")
        XCTAssertEqual(s.pluginLine, "Connected")
        XCTAssertNil(s.signInHint)
        s = try status(#", "signedIn": false, "signInCommand": ["agy", "acp", "--login"]"#)
        XCTAssertEqual(s.accountLine, "Signed out")
        XCTAssertEqual(
            s.signInHint, "To sign in, run agy acp --login on the computer, or use Sign in in its Settings → Agents.")
        s = try status(#", "installed": false, "agyPath": null, "version": null"#)
        XCTAssertTrue(s.installLine.contains("brew install --cask antigravity"))
        s = try status(#", "version": "1.4.0", "supported": false"#)
        XCTAssertTrue(s.installLine.hasPrefix("1.4.0 is older"))
    }

    func testThePermissionControlRowIsAlwaysSaid() throws {
        XCTAssertEqual(
            try status(#", "permissionControl": "on""#).permissionControlLine,
            "On · Cypher decides every Antigravity tool call")
        XCTAssertEqual(
            try status(#", "permissionControl": "off""#).permissionControlLine,
            HarnessCatalog.antigravityControlNote("off"))
        XCTAssertNil(try status("").permissionControlLine)
    }

    func testAShellWordIsQuotedOnlyWhenItNeedsIt() {
        XCTAssertEqual(AntigravityStatus.shellWord("--login"), "--login")
        XCTAssertEqual(AntigravityStatus.shellWord("a b"), "'a b'")
    }
}
