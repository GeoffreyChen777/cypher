// Settings → Providers → Antigravity on the phone reads the host's AgyStatus
// the way the desktop's Providers row and Manage dialog do
// (crates/ui/src/settings/antigravity.rs `the_hosts_status_reads_as_three_lines`,
// `the_provider_row_names_the_first_missing_step`, same cases).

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
            s.signInHint,
            "To sign in, run agy acp --login on the computer, or use Sign in in its Settings → Providers → Antigravity."
        )
        s = try status(#", "installed": false, "agyPath": null, "version": null"#)
        XCTAssertTrue(s.installLine.contains("brew install --cask antigravity-cli"))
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

    /// The Providers row: the first step missing, and the tier once signed
    /// in; off reads as not connected whatever plugin agy has.
    func testTheProviderRowNamesTheFirstMissingStep() throws {
        XCTAssertEqual(
            try status(#", "installed": false, "agyPath": null, "version": null"#).rowStatus.label, "Not installed")
        XCTAssertEqual(try status(#", "version": "1.4.0", "supported": false"#).rowStatus.label, "Update needed")
        XCTAssertEqual(try status(#", "runtimeReady": false"#).rowStatus.label, "Needs Runtime update")
        XCTAssertEqual(try status(#", "enabled": false, "plugin": "connected""#).rowStatus.label, "Not connected")
        XCTAssertEqual(try status(#", "enabled": false, "plugin": "connected""#).connectionLine, "Not connected")
        XCTAssertEqual(try status(#", "plugin": "stale""#).rowStatus.label, "Reconnect needed")
        XCTAssertEqual(try status(#", "plugin": "connected""#).rowStatus.label, "Connected")
        XCTAssertEqual(try status(#", "plugin": "connected", "signedIn": false"#).rowStatus.label, "Needs sign-in")
        let signedIn = try status(#", "plugin": "connected", "signedIn": true, "tier": "Google AI Ultra""#)
        XCTAssertEqual(signedIn.rowStatus.state, "connected")
        XCTAssertEqual(signedIn.rowStatus.label, "Signed in")
        XCTAssertEqual(signedIn.rowDetail, "Antigravity · Google AI Ultra")
        XCTAssertEqual(try status(#", "signedIn": false, "tier": "x""#).rowDetail, "Antigravity app")
    }

    func testAShellWordIsQuotedOnlyWhenItNeedsIt() {
        XCTAssertEqual(AntigravityStatus.shellWord("--login"), "--login")
        XCTAssertEqual(AntigravityStatus.shellWord("a b"), "'a b'")
    }

    func testShouldAutoProbeMatchesDesktopRule() throws {
        XCTAssertTrue(try status(#", "enabled": false, "autoConnectDisabled": false"#).shouldAutoProbe)
        XCTAssertFalse(try status(#", "enabled": false, "autoConnectDisabled": true"#).shouldAutoProbe)
        XCTAssertTrue(try status(#", "enabled": true"#).shouldAutoProbe)
        XCTAssertFalse(try status(#", "enabled": false, "supported": false"#).shouldAutoProbe)
        XCTAssertFalse(try status(#", "enabled": false, "runtimeReady": false"#).shouldAutoProbe)
        XCTAssertFalse(try status(#", "enabled": true, "signedIn": true"#).shouldAutoProbe)
    }

    /// protocol/vectors/agy-status-lines-v1.json, which the desktop's
    /// `agy_status_line_vectors` runs too.
    func testTheSharedCases() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/agy-status-lines-v1.json")
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let base = try XCTUnwrap(vector["base"] as? [String: Any])
        let cases = try XCTUnwrap(vector["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            var json = base
            json.merge(try XCTUnwrap(item["status"] as? [String: Any])) { _, new in new }
            let status = try JSONDecoder().decode(
                AntigravityStatus.self, from: JSONSerialization.data(withJSONObject: json))
            XCTAssertEqual(status.installLine, item["install"] as? String, name)
            XCTAssertEqual(status.pluginLine, item["plugin"] as? String, name)
            XCTAssertEqual(status.accountLine, item["account"] as? String, name)
            XCTAssertEqual(status.permissionControlLine, item["permissionControl"] as? String, name)
            XCTAssertEqual(status.connectionLine, item["connection"] as? String, name)
            XCTAssertEqual(status.rowStatus.label, item["row"] as? String, name)
            XCTAssertEqual(status.rowDetail, item["rowDetail"] as? String, name)
        }
    }
}
