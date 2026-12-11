// Settings → Permissions: the engine's `status.reviewer` (crates/engine/src/pi/permissions.rs
// `reviewer_problem`, docs/development/permission-fixes-2026-12.md item 3) says when the last
// review found no working reviewing model. Older engines leave it out.

import XCTest

@testable import Cypher

final class PermissionStatusReviewerTests: XCTestCase {
    private func status(_ json: String) throws -> PermissionSnapshot.Status {
        try JSONDecoder().decode(PermissionSnapshot.Status.self, from: Data(json.utf8))
    }

    func testReviewerProblemDecodes() throws {
        let decoded = try status(
            #"{"installed":true,"sandboxAvailable":true,"implementation":"seatbelt","error":null,"reviewer":"No working reviewing model: requests go to you."}"#
        )
        XCTAssertEqual(decoded.reviewer, "No working reviewing model: requests go to you.")
    }

    func testOlderEnginesLeaveItOut() throws {
        let decoded = try status(#"{"installed":true,"sandboxAvailable":true,"implementation":"seatbelt"}"#)
        XCTAssertNil(decoded.reviewer)
    }
}
