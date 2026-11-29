// DocDisk's chat2 snapshots and their `.honest` sidecar: a cursor is only
// taken as honest when the sidecar beside its snapshot names it.

import Foundation
import Loro
import XCTest
@testable import Cypher

final class DocDiskTests: XCTestCase {
    private var chatId = ""

    override func setUp() {
        chatId = "disk-\(UUID().uuidString.lowercased())"
    }

    override func tearDown() {
        let url = DocDisk.chat2URL(for: chatId)
        try? FileManager.default.removeItem(at: url)
        try? FileManager.default.removeItem(at: DocDisk.honestURL(for: url))
    }

    private func doc() throws -> LoroDoc {
        let doc = LoroDoc()
        try doc.getMap(id: "meta").insert(key: "title", v: "hello")
        doc.commit()
        return doc
    }

    private func load() -> (cursor: UInt64, honest: Bool, room: String)? {
        DocDisk.loadChat2(into: LoroDoc(), id: chatId)
    }

    func testAnHonestSaveLoadsHonest() throws {
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 42, honest: true)
        let saved = try XCTUnwrap(load())
        XCTAssertEqual(saved.cursor, 42)
        XCTAssertTrue(saved.honest)
    }

    func testADishonestSaveWithdrawsTheSidecar() throws {
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 42, honest: true)
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 43, honest: false)
        let saved = try XCTUnwrap(load())
        XCTAssertEqual(saved.cursor, 43)
        XCTAssertFalse(saved.honest)
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: DocDisk.honestURL(for: DocDisk.chat2URL(for: chatId)).path))
    }

    func testASidecarNamingAnotherCursorVouchesForNothing() throws {
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 42, honest: true)
        // A snapshot written by a build that knew nothing of the sidecar.
        let url = DocDisk.chat2URL(for: chatId)
        var data = try Data(contentsOf: url)
        data.replaceSubrange(8..<16, with: withUnsafeBytes(of: UInt64(50).littleEndian) { Data($0) })
        try data.write(to: url)
        let saved = try XCTUnwrap(load())
        XCTAssertEqual(saved.cursor, 50)
        XCTAssertFalse(saved.honest)
    }

    func testTheCursorNamesItsRoom() throws {
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 9, honest: true)
        XCTAssertEqual(load()?.room, "chat2")
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 3, honest: true, room: "e2e1")
        let saved = try XCTUnwrap(load())
        XCTAssertEqual(saved.room, "e2e1")
        XCTAssertEqual(saved.cursor, 3)
        XCTAssertTrue(saved.honest)
        // The doc stays readable whichever room the cursor names.
        let doc = LoroDoc()
        _ = DocDisk.loadChat2(into: doc, id: chatId)
        XCTAssertEqual(doc.getMap(id: "meta").get(key: "title")?.asValue()?.stringValue, "hello")
    }

    func testALedgerDescribesItsRoom() {
        XCTAssertTrue(RoomLedger().describes("chat2"))
        XCTAssertFalse(RoomLedger().describes("e2e1"))
        XCTAssertTrue(RoomLedger(room: "e2e1").describes("e2e1"))
        XCTAssertTrue(RoomLedger(room: "chat2").describes("chat2"))
        let ledger = RoomLedger(room: "e2e1")
        let decoded = try? JSONDecoder().decode(RoomLedger.self, from: JSONEncoder().encode(ledger))
        XCTAssertEqual(decoded?.describes("e2e1"), true)
    }

    func testASnapshotWithoutASidecarIsNotHonest() throws {
        DocDisk.saveChat2(doc: try doc(), id: chatId, cursor: 7)
        XCTAssertEqual(load()?.honest, false)
    }
}
