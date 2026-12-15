import XCTest

@testable import Cypher

/// protocol/vectors/chat-delete-v1.json: a chat's delete removes it and every
/// chat below it (crates/proto/tests/chat_delete_vectors.rs runs the same
/// file).
final class ChatDeleteVectorTests: XCTestCase {
    func testADeleteRemovesTheChatAndEveryDescendant() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/chat-delete-v1.json")
        let file = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(file["cases"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let chats = try XCTUnwrap(c["chats"] as? [[String: Any]]).map {
                (id: $0["id"] as? String ?? "", parent: $0["parent"] as? String)
            }
            let removes = chatAndDescendants(try XCTUnwrap(c["delete"] as? String), chats: chats)
            XCTAssertEqual(removes, try XCTUnwrap(c["removes"] as? [String]), name)
        }
    }
}
