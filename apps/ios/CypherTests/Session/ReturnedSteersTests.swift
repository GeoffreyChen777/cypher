// agy round 5 item 3: a refused run's steers come back to the composer. The
// shared rule on protocol/vectors/returned-steers-v1.json
// (crates/proto/tests/returned_steers_vectors.rs runs the same file), the
// session row's notice `draft`, and the once-per-notice hand-over.

import XCTest

@testable import Cypher

@MainActor
final class ReturnedSteersTests: XCTestCase {
    private func vectors() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/returned-steers-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testNoticeVectors() throws {
        let cases = try XCTUnwrap(try vectors()["notice"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 4)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let steers = try XCTUnwrap(vector["steers"] as? [String])
            let notice = ReturnedSteers.notice(steers)
            XCTAssertEqual(notice?.text, vector["text"] as? String, name)
            XCTAssertEqual(notice?.draft, vector["draft"] as? String, name)
        }
    }

    func testRestoreVectors() throws {
        let cases = try XCTUnwrap(try vectors()["restore"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 6)
        for vector in cases {
            let name = try XCTUnwrap(vector["name"] as? String)
            let existing = try XCTUnwrap(vector["existing"] as? String)
            let draft = try XCTUnwrap(vector["draft"] as? String)
            XCTAssertEqual(ReturnedSteers.restore(existing: existing, draft: draft), vector["expect"] as? String, name)
        }
    }

    func testTheRowsNoticeCarriesTheDraftOnlyWhenReturned() throws {
        let returned = SessionNotice(
            .object([
                "level": .string("warning"),
                "text": .string("Not sent: your 2 messages are back in the composer."),
                "at": .string("2026-12-12T21:00:00Z"),
                "draft": .string("second\n\nthird"),
            ]))
        XCTAssertEqual(returned?.draft, "second\n\nthird")
        let plain = SessionNotice(
            .object(["level": .string("info"), "text": .string("x"), "at": .string("2026-12-12T21:00:00Z")]))
        XCTAssertNotNil(plain)
        XCTAssertNil(plain?.draft)
    }
}
