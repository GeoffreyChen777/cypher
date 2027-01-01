// chat2 wire frames — the Swift twin of crates/sync/src/chat_frames.rs and
// apps/edge/src/chat/chat-frames.ts. Binary WS frames:
// `[type u8][headerLen u32 LE][header JSON][payload]`. Headers are tiny JSON;
// payloads are opaque bytes (Loro updates, the checkpoint frontier). All
// three codecs run protocol/vectors/chat-frames-v1.json; change them together
// (protocol/README.md).

import Foundation

/// Frame type bytes (shared client/server space; mirror `FRAME` in TS).
enum ChatFrameType {
    static let hello: UInt8 = 0x01
    static let state: UInt8 = 0x02
    static let rowsReq: UInt8 = 0x03
    static let row: UInt8 = 0x04
    static let rowsDone: UInt8 = 0x05
    static let push: UInt8 = 0x06
    static let ack: UInt8 = 0x07
    static let presence: UInt8 = 0x08
    static let probe: UInt8 = 0x09
    static let probeOk: UInt8 = 0x0a
    static let error: UInt8 = 0x0b
    /// Ephemeral live streaming delta (W3-4, bidirectional, 0 SQLite writes on DO).
    static let stream: UInt8 = 0x0c
    /// Peer count & ephemeral capability summary (W3-4, server -> client).
    static let peers: UInt8 = 0x0d
}

/// Capabilities declared in `FRAME.hello` (`crates/sync/src/chat_frames.rs` `CHAT_CAPS`).
enum ChatCaps {
    /// Ephemeral live streaming deltas & peer visibility (W3-4).
    static let ephemeral = "ephemeral"
    static let hello = [ephemeral]
}

/// Headers are ids + a few integers; anything bigger is a peer bug.
let chatFrameMaxHeaderBytes = 4096

struct ChatWireFrame {
    var kind: UInt8
    var header: [String: Any]
    var payload: Data
}

enum ChatWire {
    static func encode(_ kind: UInt8, header: [String: Any], payload: Data = Data()) -> Data {
        // JSONSerialization never fails on the [String: JSON-primitive] maps
        // this file builds; sortedKeys keeps output stable for the tests.
        let headerData =
            (try? JSONSerialization.data(
                withJSONObject: header,
                options: [.sortedKeys])) ?? Data("{}".utf8)
        var out = Data(capacity: 5 + headerData.count + payload.count)
        out.append(kind)
        var len = UInt32(headerData.count).littleEndian
        withUnsafeBytes(of: &len) { out.append(contentsOf: $0) }
        out.append(headerData)
        out.append(payload)
        return out
    }

    /// `nil` = malformed. Unknown type bytes are NOT rejected here (unlike
    /// the DO): the client tolerates future server frame types by skipping.
    static func decode(_ data: Data) -> ChatWireFrame? {
        guard data.count >= 5 else { return nil }
        let bytes = [UInt8](data.prefix(5))
        let kind = bytes[0]
        let headerLen = Int(
            UInt32(bytes[1]) | UInt32(bytes[2]) << 8
                | UInt32(bytes[3]) << 16 | UInt32(bytes[4]) << 24)
        guard headerLen <= chatFrameMaxHeaderBytes, 5 + headerLen <= data.count else { return nil }
        let headerData = data.subdata(in: 5..<(5 + headerLen))
        guard let obj = try? JSONSerialization.jsonObject(with: headerData),
            let header = obj as? [String: Any]
        else { return nil }
        return ChatWireFrame(
            kind: kind, header: header,
            payload: data.subdata(in: (5 + headerLen)..<data.count))
    }
}

// ── typed server headers (loose-dictionary reads; absent = 0) ───────────────

private func jsonBool(_ value: Any?) -> Bool? {
    if let number = value as? NSNumber {
        guard CFGetTypeID(number) == CFBooleanGetTypeID() else { return nil }
        return number.boolValue
    }
    return value as? Bool
}

private func jsonNonNegativeInt(_ value: Any?) -> Int? {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
    let intValue = number.intValue
    guard intValue >= 0 else { return nil }
    return intValue
}

/// The hello answer: server log metadata only — the CLIENT plans catch-up.
struct ChatStateHeader: Equatable, Sendable {
    var headSeq: UInt64
    var seqFloor: UInt64
    var checkpointSeq: UInt64
    var checkpointSize: UInt64
    var rowCount: UInt64
    var rowBytes: UInt64
    /// `e2e1`: the room is an encrypted chat's stub; its content lives in
    /// the room this names (docs/design/e2e-chats.md §5.2).
    var stub: String?
    /// True when the server negotiated `caps: ["ephemeral"]` (W3-4).
    /// Omitted by older Edge deployments (defaults to `false`).
    var ephemeral: Bool
    /// Number of other distinct ready devices currently in the room (W3-4).
    /// Omitted by older Edge deployments (defaults to `0`).
    var peers: Int
    /// True iff every other ready device also negotiated `ephemeral` (W3-4).
    /// Omitted by older Edge deployments (defaults to `false`).
    var allEphemeral: Bool

    init?(_ header: [String: Any]) {
        func u64(_ key: String) -> UInt64 { (header[key] as? NSNumber)?.uint64Value ?? 0 }
        guard header["headSeq"] is NSNumber else { return nil }
        headSeq = u64("headSeq")
        seqFloor = u64("seqFloor")
        checkpointSeq = u64("checkpointSeq")
        checkpointSize = u64("checkpointSize")
        rowCount = u64("rowCount")
        rowBytes = u64("rowBytes")
        stub = header["stub"] as? String
        ephemeral = jsonBool(header["ephemeral"]) ?? false
        peers = jsonNonNegativeInt(header["peers"]) ?? 0
        allEphemeral = jsonBool(header["allEphemeral"]) ?? false
    }
}

/// Peer count & ephemeral capability summary (`FRAME.peers`, 0x0d, W3-4).
struct ChatPeersHeader: Equatable, Sendable {
    var peers: Int
    var allEphemeral: Bool

    init(peers: Int, allEphemeral: Bool) {
        self.peers = peers
        self.allEphemeral = allEphemeral
    }

    init?(_ header: [String: Any]) {
        guard let peers = jsonNonNegativeInt(header["peers"]),
            let allEphemeral = jsonBool(header["allEphemeral"])
        else { return nil }
        self.peers = peers
        self.allEphemeral = allEphemeral
    }
}

/// Ephemeral streaming delta header (`FRAME.stream`, 0x0c, W3-4).
struct ChatStreamHeader: Equatable, Sendable {
    var device: String?

    init(device: String? = nil) {
        self.device = device
    }

    init?(_ header: [String: Any]) {
        if let raw = header["device"] {
            guard let device = raw as? String else { return nil }
            self.device = device
        } else {
            self.device = nil
        }
    }
}

/// Live peer visibility & ephemeral capability reported by a Wave 3 ChatRoom
/// (`FRAME.state` and `FRAME.peers`, W3-4).
struct ChatPeerState: Equatable, Sendable {
    var ephemeral = false
    var peers = 0
    var allEphemeral = false
}

// ── catch-up planning (pure — the client-side precision rule) ───────────────

enum ChatCatchUpPlan: Equatable {
    /// Local doc already contains the checkpoint frontier (or there is no
    /// checkpoint): stream rows only.
    case rowsOnly(after: UInt64)
    /// Fetch + import the checkpoint first, then rows after it.
    case checkpointThenRows(after: UInt64)
}

/// Decide the catch-up path from the hello state (chat_client.rs
/// plan_catch_up, decision table pinned by its tests):
/// - cursor > headSeq means the server lost state — treat the cursor as fresh;
/// - checkpoint presence is the SIZE, not the seq (a freshly seeded room's
///   checkpoint legitimately covers seq 0);
/// - a contained frontier skips rows the checkpoint already covers.
func chatPlanCatchUp(
    cursor: UInt64, state: ChatStateHeader,
    frontierContained: Bool
) -> ChatCatchUpPlan {
    let cursor = cursor > state.headSeq ? 0 : cursor
    if state.checkpointSize == 0 {
        return .rowsOnly(after: cursor)
    }
    if frontierContained {
        return .rowsOnly(after: max(cursor, state.checkpointSeq))
    }
    return .checkpointThenRows(after: state.checkpointSeq)
}
