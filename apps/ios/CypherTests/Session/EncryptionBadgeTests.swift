// Which encryption mark a chat carries (EncryptionBadge) and when its page
// shows the no-key notice, over protocol/vectors/encryption-marks-v1.json:
// the desktop runs the same cases (crates/proto/tests/encryption_marks_vectors.rs).

import XCTest

@testable import Cypher

final class EncryptionBadgeTests: XCTestCase {
    private func cases() throws -> [[String: Any]] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/encryption-marks-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        XCTAssertEqual(root["version"] as? Int, 1)
        return try XCTUnwrap(root["cases"] as? [[String: Any]])
    }

    /// The vector's `state` as the key ring's status reports it: the
    /// default comes from the policy record, as on a real ring.
    private func status(_ state: [String: Any]) throws -> E2EStatus {
        var status = E2EStatus()
        status.switchValue = try XCTUnwrap(state["switch"] as? String)
        status.policy = (state["newChats"] as? String).map {
            E2EPolicyRecord(v: 1, rev: 1, newChats: $0, since: 0, by: "mac", at: 0, sig: "")
        }
        status.keyVersion = try XCTUnwrap(state["keyHeld"] as? Bool) ? 1 : nil
        status.synced = try XCTUnwrap(state["synced"] as? Bool)
        return status
    }

    /// The vector's `chatEncryption` as the chat row carries it (proto
    /// `Chat.encryption` is derived from the same two fields).
    private func chat(_ encryption: String?) -> Chat {
        Chat(
            id: "c", deviceId: "mac", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
            config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil,
            e2e: encryption.flatMap { $0 == "requested" ? nil : E2ERowE2e(v: 1, state: $0, keys: [], since: nil) },
            encryptRequestedAt: encryption == "requested" ? 5 : nil)
    }

    func testVectors() throws {
        let all = try cases()
        XCTAssertGreaterThanOrEqual(all.count, 17)
        for vector in all {
            let name = try XCTUnwrap(vector["name"] as? String)
            let state = try (vector["state"] as? [String: Any]).map(status)
            let row = chat(vector["chatEncryption"] as? String)
            let expect = try XCTUnwrap(vector["expect"] as? [String: Any], name)
            let badge = EncryptionBadge.forChat(row, state: state)
            XCTAssertEqual(badge.identifier, expect["mark"] as? String, name)
            XCTAssertEqual(
                EncryptionBadge.lockedHere(chatEncrypted: row.isEncrypted, state: state), expect["locked"] as? Bool,
                name)
        }
    }

    /// Each mark draws its own glyph and says what it means; no mark draws
    /// nothing. The header always explains an encrypted chat.
    func testGlyphsAndTheHeader() throws {
        XCTAssertNil(EncryptionBadge.none.symbol)
        XCTAssertNil(EncryptionBadge.none.explanation)
        XCTAssertEqual(EncryptionBadge.encrypted.symbol, "lock.fill")
        XCTAssertEqual(EncryptionBadge.plaintext.symbol, "lock.open")
        XCTAssertEqual(
            EncryptionBadge.plaintext.explanation,
            "Not end-to-end encrypted. Cloudflare and the Cypher server can read this chat.")
        XCTAssertEqual(
            EncryptionBadge.encrypted.explanation,
            "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat.")

        let encryptedDefault = try status(["switch": "auto", "newChats": "encrypted", "keyHeld": true, "synced": true])
        let plainDefault = try status(["switch": "manual", "keyHeld": true, "synced": true])
        XCTAssertEqual(EncryptionBadge.forChat(chat("on"), state: encryptedDefault), .none)
        XCTAssertEqual(EncryptionBadge.forHeader(chat("on"), state: encryptedDefault), .encrypted)
        XCTAssertEqual(EncryptionBadge.forHeader(chat("on"), state: nil), .encrypted)
        XCTAssertEqual(EncryptionBadge.forHeader(chat(nil), state: encryptedDefault), .plaintext)
        XCTAssertEqual(EncryptionBadge.forHeader(chat(nil), state: plainDefault), .none)
        XCTAssertEqual(EncryptionBadge.forHeader(chat("converting"), state: plainDefault), .none)
    }
}
