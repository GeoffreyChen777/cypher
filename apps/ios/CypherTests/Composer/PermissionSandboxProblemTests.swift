// Settings → Permissions with the sandbox unavailable: the engine's `status.problem`
// (crates/engine/src/pi/sandbox_host.rs) decodes from every case of
// protocol/vectors/sandbox-host-v1.json, the detail is its reason, and the words match the
// desktop's (`display`). Older engines leave it out.

import XCTest

@testable import Cypher

final class PermissionSandboxProblemTests: XCTestCase {
    private func vectors() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/sandbox-host-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testEveryCaseDecodesAndReadsAsItsReason() throws {
        let cases = try XCTUnwrap(try vectors()["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 12)
        var commands = 0
        var systemCommands = 0
        for item in cases {
            let name = item["name"] as? String ?? "?"
            let expected = try XCTUnwrap(item["problem"] as? [String: Any], name)
            let json: [String: Any] = [
                "installed": true, "sandboxAvailable": false, "error": "raw", "problem": expected,
            ]
            let status = try JSONDecoder().decode(
                PermissionSnapshot.Status.self, from: JSONSerialization.data(withJSONObject: json))
            let problem = try XCTUnwrap(status.problem, name)
            XCTAssertEqual(problem.reason, expected["reason"] as? String, name)
            XCTAssertEqual(problem.why, expected["why"] as? String, name)
            XCTAssertEqual(problem.command, expected["command"] as? String, name)
            XCTAssertEqual(problem.systemCommand, expected["systemCommand"] as? String, name)
            XCTAssertEqual(status.unavailableDetail, "\(problem.why)\(SandboxFixText.suffix)", name)
            // The fix: the scoped command under the scoped lead, the system-wide one (only
            // `userns-disabled` has one) under the lead that says it is system-wide.
            if let command = expected["command"] as? String {
                XCTAssertEqual(problem.fix?.lead, SandboxFixText.fixLead, name)
                XCTAssertEqual(problem.fix?.command, command, name)
            } else if let command = expected["systemCommand"] as? String {
                XCTAssertEqual(problem.reason, "userns-disabled", name)
                XCTAssertEqual(problem.fix?.lead, SandboxFixText.fixLeadSystem, name)
                XCTAssertEqual(problem.fix?.command, command, name)
                systemCommands += 1
            } else {
                XCTAssertNil(problem.fix, name)
            }
            if problem.command != nil { commands += 1 }
        }
        XCTAssertGreaterThan(commands, 0)
        XCTAssertGreaterThan(systemCommands, 0)
    }

    func testTheWordsAreTheDesktops() throws {
        let display = try XCTUnwrap(try vectors()["display"] as? [String: String])
        XCTAssertEqual(display["suffix"], SandboxFixText.suffix)
        XCTAssertEqual(display["fixLead"], SandboxFixText.fixLead)
        XCTAssertEqual(display["fixLeadSystem"], SandboxFixText.fixLeadSystem)
        XCTAssertEqual(display["copy"], SandboxFixText.copy)
        XCTAssertEqual(display["recheck"], SandboxFixText.recheck)
        XCTAssertEqual(display["recheckNote"], SandboxFixText.recheckNote)
    }

    func testOlderEnginesLeaveItOut() throws {
        let status = try JSONDecoder().decode(
            PermissionSnapshot.Status.self,
            from: Data(#"{"installed":true,"sandboxAvailable":false,"error":"Landstrip said no."}"#.utf8))
        XCTAssertNil(status.problem)
        XCTAssertEqual(status.unavailableDetail, "Landstrip said no.\(SandboxFixText.suffix)")
    }
}
