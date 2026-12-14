import XCTest

@testable import Cypher

/// protocol/vectors/sealed-writes-v1.json: a write to an encrypted row by a
/// device without its write key, as the desktop's `seal_set` does it
/// (crates/doc/src/registry/tests.rs runs the same file).
final class SealedWritesVectorTests: XCTestCase {
    func testWritesWithoutAKeyFollowTheSharedTable() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/sealed-writes-v1.json")
        let file = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(file["cases"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let kind = try XCTUnwrap(c["kind"] as? String)
            let state = try XCTUnwrap(c["rowState"] as? String)
            let set = try XCTUnwrap(c["set"] as? [String: Any]).mapValues(JSONValue.init(any:))
            // The row that keys `kind` (its own for chats, the chat's for
            // sessions), switched or not, with no key this device holds.
            let e2e = JSONValue(any: ["v": 1, "state": state, "keys": [Any]()])
            let doc = RegistryDoc(deviceId: "phone")
            doc.applyState(
                seq: 1, full: true, gcFloor: 0,
                rows: [
                    RegistryRow(
                        kind: "chats", id: "row-1", seq: 1, deleted: false, delHlc: nil,
                        fields: ["id": .string("row-1"), "e2e": e2e],
                        clocks: ["id": "0001-000000-x", "e2e": "0001-000000-x"])
                ])
            let written = doc.sealedForWrite(kind: kind, id: "row-1", set: set)
            let expected = try XCTUnwrap(c["write"] as? [String: Any]).mapValues(JSONValue.init(any:))
            XCTAssertEqual(written, expected, "\(name): written now")
            let held = doc.held[.init(kind: kind, id: "row-1")].map { Array($0.keys).sorted() } ?? []
            XCTAssertEqual(held, try XCTUnwrap(c["held"] as? [String]), "\(name): held")
            let dropped = set.keys.filter { written[$0] == nil && !held.contains($0) }.sorted()
            XCTAssertEqual(dropped, try XCTUnwrap(c["dropped"] as? [String]), "\(name): left out")
        }
    }
}
