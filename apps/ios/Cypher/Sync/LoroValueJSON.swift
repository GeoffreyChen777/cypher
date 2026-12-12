// LoroValue ⇄ Swift bridging: deep-value readers for the mirrors, and a
// JSON-shaped writer for nested command payloads (the Swift analogue of
// schema.rs `loro_value_from_json`).

import Foundation
import Loro

extension LoroValue {
    var stringValue: String? {
        if case .string(let v) = self { return v }
        return nil
    }

    var i64Value: Int64? {
        switch self {
        case .i64(let v): return v
        case .double(let v): return Int64(v)
        default: return nil
        }
    }

    var boolValue: Bool? {
        if case .bool(let v) = self { return v }
        return nil
    }

    var listValue: [LoroValue]? {
        if case .list(let v) = self { return v }
        return nil
    }

    var mapValue: [String: LoroValue]? {
        if case .map(let v) = self { return v }
        return nil
    }

    /// Loose JSON-ish projection for payload fields (tool call details).
    var jsonObject: Any {
        switch self {
        case .null: return NSNull()
        case .bool(let v): return v
        case .double(let v): return v
        case .i64(let v): return v
        case .binary(let v): return v
        case .string(let v): return v
        case .list(let v): return v.map(\.jsonObject)
        case .map(let v): return v.mapValues(\.jsonObject)
        case .container: return NSNull()
        }
    }

    /// The same projection as `jsonObject`, hashable, for a render model's
    /// fields (a tool call's list of todo items or patch changes).
    var hashableValue: AnyHashable {
        switch self {
        case .null, .container: return NSNull()
        case .bool(let v): return v
        case .double(let v): return v
        case .i64(let v): return v
        case .binary(let v): return v
        case .string(let v): return v
        case .list(let v): return v.map(\.hashableValue)
        case .map(let v): return v.mapValues(\.hashableValue)
        }
    }

    /// The value as command signing encodes it (CommandSignature.swift).
    var commandValue: CommandValue {
        switch self {
        case .null: return .null
        case .bool(let v): return .bool(v)
        case .double(let v): return .double(v)
        case .i64(let v): return .i64(v)
        case .binary(let v): return .binary(v)
        case .string(let v): return .string(v)
        case .list(let v): return .list(v.map(\.commandValue))
        case .map(let v): return .map(v.mapValues(\.commandValue))
        case .container: return .unsupported
        }
    }

    /// Build a LoroValue from Encodable JSON (command payloads).
    static func fromJSON(_ any: Any) -> LoroValue {
        switch any {
        case is NSNull: return .null
        case let b as Bool: return .bool(value: b)
        case let n as NSNumber:
            // NSNumber bools are handled above; integers stay i64 like serde.
            if CFNumberIsFloatType(n) { return .double(value: n.doubleValue) }
            return .i64(value: n.int64Value)
        case let s as String: return .string(value: s)
        case let arr as [Any]: return .list(value: arr.map { fromJSON($0) })
        case let dict as [String: Any]: return .map(value: dict.mapValues { fromJSON($0) })
        default: return .null
        }
    }
}
