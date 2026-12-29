// Device trust on the iPhone: the shared vectors in
// protocol/vectors/device-trust-v1.json (run by the Rust and TypeScript
// implementations too, protocol/README.md), and DeviceTrustStore's joining
// flow against an in-memory edge — including an edge that swaps the device
// list.

import CryptoKit
import XCTest

@testable import Cypher

private func vectors() throws -> [String: Any] {
    let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/device-trust-v1.json")
    return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
}

private func decode<T: Decodable>(_ type: T.Type, _ value: Any?) throws -> T {
    try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: try XCTUnwrap(value)))
}

/// The edge's TrustRoom in memory. Appends are validated like the real one.
private actor FakeTrustEdge: TrustEdge {
    var entries: [TrustEntry] = []
    var e2eHead: E2EHead?
    var mailboxes: [String: Data] = [:]

    /// Chain reads served.
    var reads = 0

    func chain() async throws -> [TrustEntry] {
        reads += 1
        return entries
    }
    func chainResponse() async throws -> TrustChainResponse {
        reads += 1
        return TrustChainResponse(entries: entries, e2eHead: e2eHead)
    }
    func setE2EHead(_ head: E2EHead?) { e2eHead = head }
    func put(mailbox: String, slot: String, body: Data) async throws { mailboxes["\(mailbox)/\(slot)"] = body }
    func get(mailbox: String, slot: String) async throws -> Data? { mailboxes["\(mailbox)/\(slot)"] }
    func delete(mailbox: String) async throws { mailboxes = mailboxes.filter { !$0.key.hasPrefix(mailbox) } }

    func replace(_ entries: [TrustEntry]) { self.entries = entries }
    func append(_ entry: TrustEntry) throws {
        _ = try TrustChain.verify(entries + [entry])
        entries.append(entry)
    }
}

private final class MemoryKeyStore: TrustKeyStore, @unchecked Sendable {
    private var keys: [String: TrustKeys] = [:]
    func load(deviceId: String) -> TrustKeys? { keys[deviceId] }
    func save(_ keys: TrustKeys, deviceId: String) { self.keys[deviceId] = keys }
}

/// A desktop in the test: signs entries the way crates/trust does.
private struct Desktop {
    let id: String
    let keys = TrustKeys(sign: .init(), dh: .init())
    var record: TrustDevicePublic { keys.record(id: id, name: "Desktop \(id)") }

    func sign(seq: Int, after chain: [TrustEntry], kind: String, device: TrustDevicePublic) throws -> TrustEntry {
        let prev = chain.last.map { TrustHex.encode($0.hash) } ?? String(repeating: "0", count: 64)
        let unsigned = TrustEntry(
            seq: UInt64(seq), prev: prev, kind: kind, device: device, at: 1, signer: id,
            sig: String(repeating: "0", count: 128))
        let signature = try keys.sign.signature(for: unsigned.signingBytes)
        return TrustEntry(
            seq: unsigned.seq, prev: prev, kind: kind, device: device, at: 1, signer: id,
            sig: TrustHex.encode(signature))
    }
}

final class DeviceTrustVectorTests: XCTestCase {
    func testSharedChainVectors() throws {
        let file = try vectors()
        let chain = try XCTUnwrap(file["chain"] as? [String: Any])
        let entries = try decode([TrustEntry].self, chain["entries"])
        let raw = try XCTUnwrap(chain["entries"] as? [[String: Any]])
        for (entry, raw) in zip(entries, raw) {
            XCTAssertEqual(TrustHex.encode(entry.signingBytes), raw["signingBytes"] as? String)
            XCTAssertEqual(TrustHex.encode(entry.hash), raw["hash"] as? String)
        }
        let verified = try TrustChain.verify(entries)
        XCTAssertEqual(verified.members.keys.sorted(), chain["members"] as? [String])
        XCTAssertEqual(verified.removed.sorted(), chain["removed"] as? [String])
        XCTAssertEqual(verified.requirePaired, chain["requirePaired"] as? Bool)
        XCTAssertEqual(verified.receiveOnly.sorted(), chain["receiveOnly"] as? [String])
        XCTAssertEqual(TrustHex.encode(try XCTUnwrap(verified.head)), raw.last?["hash"] as? String)
        if case .same = try verified.compare(entries) {} else { XCTFail("expected .same") }
        if case .behind = try verified.compare(Array(entries.prefix(2))) {} else { XCTFail("expected .behind") }
        let shorter = try TrustChain.verify(Array(entries.prefix(2)))
        if case .ahead = try shorter.compare(entries) {} else { XCTFail("expected .ahead") }

        for d in try XCTUnwrap(file["devices"] as? [[String: Any]]) {
            let pub = try decode(TrustDevicePublic.self, d["public"])
            XCTAssertEqual(pub.fingerprint, d["fingerprint"] as? String, pub.id)
            let sign = try Curve25519.Signing.PrivateKey(
                rawRepresentation: XCTUnwrap(TrustHex.decode(d["signSecret"] as? String ?? "")))
            let dh = try Curve25519.KeyAgreement.PrivateKey(
                rawRepresentation: XCTUnwrap(TrustHex.decode(d["dhSecret"] as? String ?? "")))
            XCTAssertEqual(TrustHex.encode(sign.publicKey.rawRepresentation), pub.signPub, pub.id)
            XCTAssertEqual(TrustHex.encode(dh.publicKey.rawRepresentation), pub.dhPub, pub.id)
        }

        for invalid in try XCTUnwrap(file["invalidChains"] as? [[String: Any]]) {
            let name = invalid["name"] as? String ?? ""
            XCTAssertThrowsError(try TrustChain.verify(decode([TrustEntry].self, invalid["entries"])), name) {
                XCTAssertEqual(($0 as? TrustRefusal)?.reason, invalid["reason"] as? String, name)
            }
        }
    }

    func testSharedPairingAndNoiseVectors() throws {
        let file = try vectors()
        let pairing = try XCTUnwrap(file["pairing"] as? [String: Any])
        let code = try XCTUnwrap(PairingCode(try XCTUnwrap(pairing["input"] as? String)))
        XCTAssertEqual(code.display, pairing["display"] as? String)
        XCTAssertEqual(code.mailbox, pairing["mailbox"] as? String)
        let join = try XCTUnwrap(pairing["join"] as? [String: Any])
        let device = try decode(TrustDevicePublic.self, join["device"])
        XCTAssertEqual(TrustHex.encode(code.joinMac(device)), join["mac"] as? String)
        let joinMAC = try XCTUnwrap(TrustHex.decode(try XCTUnwrap(join["mac"] as? String)))
        let wrongCode = try XCTUnwrap(PairingCode("ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ"))
        XCTAssertTrue(PairingCode.same(code.joinMac(device), joinMAC))
        XCTAssertFalse(PairingCode.same(wrongCode.joinMac(device), joinMAC))
        XCTAssertFalse(PairingCode.same(code.joinMac(device), joinMAC.dropLast()))
        let welcome = try XCTUnwrap(pairing["welcome"] as? [String: Any])
        let welcomeMac = code.welcomeMac(
            seq: try XCTUnwrap((welcome["seq"] as? NSNumber)?.uint64Value),
            entry: try XCTUnwrap(TrustHex.decode(welcome["entry"] as? String ?? "")),
            device: device)
        XCTAssertEqual(TrustHex.encode(welcomeMac), welcome["mac"] as? String)
        let expected = try XCTUnwrap(TrustHex.decode(try XCTUnwrap(welcome["mac"] as? String)))
        XCTAssertTrue(PairingCode.same(welcomeMac, expected))
        XCTAssertNil(PairingCode("0000-0000-0000-0000-000U"))
        XCTAssertNil(PairingCode("0000"))

        let noise = try XCTUnwrap(file["noise"] as? [String: Any])
        XCTAssertEqual(noise["pattern"] as? String, NoiseInitiator.pattern)
        let hostId = try XCTUnwrap(noise["host"] as? String)
        XCTAssertEqual(TrustHex.encode(NoiseInitiator.prologue(hostDeviceId: hostId)), noise["prologue"] as? String)
        let devices = try XCTUnwrap(file["devices"] as? [[String: Any]])
        func vectorDevice(_ id: String) throws -> [String: Any] {
            try XCTUnwrap(devices.first { ($0["public"] as? [String: Any])?["id"] as? String == id })
        }
        let clientId = try XCTUnwrap(noise["client"] as? String)
        let client = try vectorDevice(clientId)
        let host = try vectorDevice(hostId)
        func makeInitiator() throws -> NoiseInitiator {
            NoiseInitiator(
                local: try .init(rawRepresentation: XCTUnwrap(TrustHex.decode(client["dhSecret"] as? String ?? ""))),
                hostDeviceId: hostId,
                hostKey: try .init(
                    rawRepresentation: XCTUnwrap(
                        TrustHex.decode((host["public"] as? [String: Any])?["dhPub"] as? String ?? ""))),
                ephemeral: try .init(
                    rawRepresentation: XCTUnwrap(TrustHex.decode(noise["clientEphemeral"] as? String ?? ""))))
        }
        var initiator = try makeInitiator()
        let first = try initiator.first(localDeviceId: clientId)
        XCTAssertEqual(TrustHex.encode(first), noise["first"] as? String)
        let replyData = try XCTUnwrap(TrustHex.decode(noise["reply"] as? String ?? ""))
        var session = try initiator.finish(reply: replyData)

        let messages = try XCTUnwrap(noise["messages"] as? [[String: Any]])
        for message in messages {
            let len = try XCTUnwrap((message["plaintextLen"] as? NSNumber)?.intValue)
            let plaintext = Data((0..<len).map { UInt8($0 % 251) })
            if message["from"] as? String == "client" {
                let fragments = try session.seal(plaintext)
                if let expected = message["fragments"] as? [String] {
                    XCTAssertEqual(fragments.map(TrustHex.encode), expected, "client message of \(len) bytes")
                } else {
                    let hashes = fragments.map { TrustHex.encode(Data(SHA256.hash(data: $0))) }
                    XCTAssertEqual(hashes, message["fragmentSha256"] as? [String], "client message of \(len) bytes")
                }
            } else {
                var opened: Data?
                for fragment in try XCTUnwrap(message["fragments"] as? [String]) {
                    opened = try session.open(try XCTUnwrap(TrustHex.decode(fragment)))
                }
                XCTAssertEqual(opened, plaintext, "host message of \(len) bytes")
            }
        }

        // A tampered fragment is refused.
        var replay = try makeInitiator()
        _ = try replay.first(localDeviceId: clientId)
        var fresh = try replay.finish(reply: replyData)
        let hostMessage = try XCTUnwrap(messages.first { $0["from"] as? String == "host" })
        var broken = try XCTUnwrap(TrustHex.decode(try XCTUnwrap((hostMessage["fragments"] as? [String])?.first)))
        broken[broken.startIndex + 3] ^= 1
        XCTAssertThrowsError(try fresh.open(broken))
    }

    func testRefusalsReadLikeTheDesktop() {
        XCTAssertTrue(DeviceRelayClient.refusalMessage("untrusted_device").contains("isn't paired"))
        XCTAssertTrue(DeviceRelayClient.refusalMessage("other").contains("(other)"))
    }
}

@MainActor
final class DeviceTrustStoreTests: XCTestCase {
    private var directory: URL!

    override func setUp() async throws {
        directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private func store(_ edge: FakeTrustEdge, keys: MemoryKeyStore = MemoryKeyStore()) -> DeviceTrustStore {
        DeviceTrustStore(
            deviceId: "ios-1", deviceName: "iPhone", userId: "user-1", edge: edge,
            keyStore: keys, chainDirectory: directory)
    }

    /// The desktop's side of pairing: wait for the join, approve it.
    private func approve(on edge: FakeTrustEdge, desktop: Desktop, code: PairingCode) async throws -> TrustEntry {
        var request: Data?
        try await waitUntil("the phone's join request") {
            request = try await edge.get(mailbox: code.mailbox, slot: "join")
            return request != nil
        }
        struct Join: Decodable {
            let device: TrustDevicePublic
            let mac: String
        }
        let join = try JSONDecoder().decode(Join.self, from: XCTUnwrap(request))
        XCTAssertEqual(TrustHex.encode(code.joinMac(join.device)), join.mac)
        let chain = try await edge.chain()
        let add = try desktop.sign(seq: chain.count, after: chain, kind: "add", device: join.device)
        try await edge.append(add)
        let welcome: [String: Any] = [
            "seq": add.seq, "entry": TrustHex.encode(add.hash),
            "mac": TrustHex.encode(code.welcomeMac(seq: add.seq, entry: add.hash, device: join.device)),
        ]
        try await edge.put(
            mailbox: code.mailbox, slot: "welcome", body: JSONSerialization.data(withJSONObject: welcome))
        return add
    }

    private func founded(by desktop: Desktop) async throws -> FakeTrustEdge {
        let edge = FakeTrustEdge()
        try await edge.append(desktop.sign(seq: 0, after: [], kind: "add", device: desktop.record))
        return edge
    }

    func testJoiningWithACodeMakesTheDesktopsTrusted() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        await trust.sync()
        XCTAssertEqual(trust.phase, .unpaired)
        XCTAssertNil(trust.hostKey(for: "mac-1"))

        let code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        XCTAssertTrue(trust.joining)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }
        XCTAssertFalse(trust.joining)
        XCTAssertEqual(trust.hostKey(for: "mac-1")?.rawRepresentation, desktop.keys.dh.publicKey.rawRepresentation)
        XCTAssertEqual(trust.members.map(\.id).sorted(), ["ios-1", "mac-1"])

        // A new policy from the desktop reaches the phone on its next sync.
        let chain = try await edge.chain()
        try await edge.append(
            desktop.sign(seq: chain.count, after: chain, kind: "requirePaired", device: desktop.record))
        await trust.sync()
        XCTAssertTrue(trust.requirePaired)
    }

    /// Chain-head pushes (T1): a head that differs from the phone's chain reads
    /// the chain at once instead of on the next minute.
    func testAMovedChainHeadReadsTheChainAtOnce() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        trust.start()
        defer { trust.stop() }
        try await waitUntil("the first read") { await edge.reads == 1 }
        trust.registryJoined()
        trust.registryHead(2)
        try await waitUntil("the read for the moved head", timeout: .seconds(5)) { await edge.reads == 2 }
    }

    func testChainSyncForwardsPiggybackedE2EHead() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        var received: [E2EHead] = []
        trust.onE2EHead = { received.append($0) }

        await trust.sync()
        XCTAssertTrue(received.isEmpty, "absent e2eHead from older Worker forwards nothing")

        let head = E2EHead(keys: 2, recoveryRev: 1, policyRev: 3, rev: 7)
        await edge.setE2EHead(head)
        await trust.sync()
        XCTAssertEqual(received, [head])
    }

    func testSharedCommandSigningVectors() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/command-signing-v1.json")
        let file = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        enum VectorError: Error { case invalidTag }
        func value(_ tagged: Any) throws -> CommandValue {
            guard let object = tagged as? [String: Any], object.count == 1, let (tag, inner) = object.first
            else { throw VectorError.invalidTag }
            switch tag {
            case "null": return .null
            case "bool": return .bool(try XCTUnwrap(inner as? Bool))
            case "i64": return .i64(try XCTUnwrap(Int64(try XCTUnwrap(inner as? String))))
            case "double": return .double(try XCTUnwrap(inner as? NSNumber).doubleValue)
            case "string": return .string(try XCTUnwrap(inner as? String))
            case "binary": return .binary(try XCTUnwrap(TrustHex.decode(try XCTUnwrap(inner as? String))))
            case "list": return .list(try XCTUnwrap(inner as? [Any]).map(value))
            case "map": return .map(try XCTUnwrap(inner as? [String: Any]).mapValues(value))
            default: throw VectorError.invalidTag
            }
        }
        XCTAssertThrowsError(try value(["unknown": [:] as [String: Any]]))
        XCTAssertThrowsError(try value(["bool": false, "null": NSNull()] as [String: Any]))
        for testCase in try XCTUnwrap(file["cases"] as? [[String: Any]]) {
            let bytes = CommandSigning.signingBytes(
                chatId: testCase["chatId"] as! String,
                fields: try XCTUnwrap(testCase["fields"] as? [String: Any]).mapValues(value))
            XCTAssertEqual(TrustHex.encode(bytes), testCase["signingBytes"] as? String, "\(testCase["name"]!)")
        }
    }

    func testThePhoneSignsCommandsOnlyWhilePaired() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        await trust.sync()
        let bytes = CommandSigning.signingBytes(chatId: "chat", fields: ["id": .string("c1")])
        XCTAssertNil(trust.signCommand(bytes), "unpaired")

        let code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }
        let sig = try XCTUnwrap(trust.signCommand(bytes).flatMap(TrustHex.decode))
        XCTAssertTrue(trust.keys.sign.publicKey.isValidSignature(sig, for: bytes))
        // Only command bytes: never a trust entry.
        XCTAssertNil(trust.signCommand(Data("cypher-trust-entry-v1\u{0}".utf8)))
    }

    func testLaunchRecordsCountFromFullControlMembersAndThePhone() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        await trust.sync()
        let code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }

        let bytes = CommandSigning.signingBytes(
            chatId: "chat",
            fields: ["kind": .string("host"), "host": .string("mac-1"), "at": .i64(1), "signer": .string("mac-1")])
        let byDesktop = TrustHex.encode(try desktop.keys.sign.signature(for: bytes))
        XCTAssertTrue(trust.trustsRecord(signer: "mac-1", signingBytes: bytes, sig: byDesktop))
        XCTAssertFalse(trust.trustsRecord(signer: "ios-1", signingBytes: bytes, sig: byDesktop), "claimed for another")
        var changed = bytes
        changed.append(0)
        XCTAssertFalse(trust.trustsRecord(signer: "mac-1", signingBytes: changed, sig: byDesktop))
        let byPhone = try XCTUnwrap(trust.signCommand(bytes))
        XCTAssertTrue(trust.trustsRecord(signer: "ios-1", signingBytes: bytes, sig: byPhone))
    }

    func testAJoinerRefusesADeviceListTheDesktopDidNotApprove() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        await trust.sync()
        let code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        // Before the phone fetches it, the edge swaps in its own group that
        // also "adds" the phone.
        let attacker = Desktop(id: "attacker")
        let genesis = try attacker.sign(seq: 0, after: [], kind: "add", device: attacker.record)
        let phone = trust.keys.record(id: "ios-1", name: "iPhone")
        let fake = [genesis, try attacker.sign(seq: 1, after: [genesis], kind: "add", device: phone)]
        await edge.replace(fake)
        try await waitUntil("the trust state") { !trust.joining }
        XCTAssertNotEqual(trust.phase, .paired)
        XCTAssertNotNil(trust.error)
        XCTAssertNil(trust.hostKey(for: "attacker"))
    }

    func testTheChainNeverRollsBackAndSurvivesARestart() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let keys = MemoryKeyStore()
        let trust = store(edge, keys: keys)
        await trust.sync()
        let code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }

        let attacker = Desktop(id: "attacker")
        await edge.replace([try attacker.sign(seq: 0, after: [], kind: "add", device: attacker.record)])
        await trust.sync()
        XCTAssertTrue(trust.conflict)
        XCTAssertEqual(trust.phase, .paired)
        XCTAssertNil(trust.hostKey(for: "attacker"))

        let reopened = store(edge, keys: keys)
        XCTAssertEqual(reopened.phase, .paired)
        XCTAssertNotNil(reopened.hostKey(for: "mac-1"))
    }

    func testARemovedPhoneRejoinsWithNewKeys() async throws {
        let desktop = Desktop(id: "mac-1")
        let edge = try await founded(by: desktop)
        let trust = store(edge)
        await trust.sync()
        var code = try XCTUnwrap(PairingCode("ABCD-EFGH-JKMN-PQRS-TVWX"))
        trust.join(code: code.display)
        let added = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }

        var chain = try await edge.chain()
        try await edge.append(desktop.sign(seq: chain.count, after: chain, kind: "remove", device: added.device))
        await trust.sync()
        XCTAssertEqual(trust.phase, .removed)
        XCTAssertNil(trust.hostKey(for: "mac-1"))

        let oldKey = trust.keys.dh.publicKey.rawRepresentation
        code = try XCTUnwrap(PairingCode("ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZ1"))
        trust.join(code: code.display)
        _ = try await approve(on: edge, desktop: desktop, code: code)
        try await waitUntil("the trust state") { trust.phase == .paired }
        XCTAssertNotEqual(trust.keys.dh.publicKey.rawRepresentation, oldKey)
        chain = try await edge.chain()
        XCTAssertEqual(chain.last?.device.dhPub, TrustHex.encode(trust.keys.dh.publicKey.rawRepresentation))
    }

    func testCodesAreCheckedBeforeAnythingIsSent() async throws {
        let edge = FakeTrustEdge()
        let trust = store(edge)
        trust.join(code: "not a code")
        XCTAssertFalse(trust.joining)
        XCTAssertNotNil(trust.error)
        let sent = await edge.mailboxes
        XCTAssertTrue(sent.isEmpty)
    }
}
