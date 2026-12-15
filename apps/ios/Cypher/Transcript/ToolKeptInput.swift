// What a tool call kept of its input in the chat doc, read back as labelled
// lines (cypher-proto tool_kept.rs `kept_lines`; the rule is the tool
// catalogue's `keep` column, protocol/vectors/tool-display-v1.json). The host
// keeps the fields; the phone only reads them, so nothing here filters or caps.

import Foundation
import Loro

/// A JSON value as the doc keeps it in a tool call's input.
indirect enum KeptValue: Hashable, @unchecked Sendable {
    case string(String)
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case list([KeptValue])
    case object([String: KeptValue])

    /// From a doc value; binary, null and containers are not input.
    init?(_ value: LoroValue) {
        switch value {
        case .string(let v): self = .string(v)
        case .bool(let v): self = .bool(v)
        case .i64(let v): self = .int(v)
        case .double(let v): self = .double(v)
        case .list(let v): self = .list(v.compactMap(KeptValue.init))
        case .map(let v): self = .object(v.compactMapValues(KeptValue.init))
        default: return nil
        }
    }

    /// From a JSONSerialization value (the tests' vectors).
    init?(json: Any) {
        switch json {
        case let v as String: self = .string(v)
        case let v as NSNumber:
            if CFGetTypeID(v) == CFBooleanGetTypeID() {
                self = .bool(v.boolValue)
            } else if CFNumberIsFloatType(v) {
                self = .double(v.doubleValue)
            } else {
                self = .int(v.int64Value)
            }
        case let v as [Any]: self = .list(v.compactMap { KeptValue(json: $0) })
        case let v as [String: Any]: self = .object(v.compactMapValues { KeptValue(json: $0) })
        default: return nil
        }
    }

    var stringValue: String? {
        if case .string(let v) = self { return v }
        return nil
    }

    /// A scalar as a line reads it (tool_kept.rs `scalar_text`): text as is,
    /// yes/no, a number as JSON writes it.
    var scalarText: String {
        switch self {
        case .string(let v): return v
        case .bool(let v): return v ? "yes" : "no"
        case .int(let v): return "\(v)"
        case .double(let v): return "\(v)"
        case .list, .object: return ""
        }
    }
}

/// One line of an expanded row: a label and its text (may span lines).
struct KeptLine: Hashable {
    let label: String
    let text: String
}

extension RenderToolCall {
    /// A kept input field as text.
    func inputString(_ key: String) -> String? { input[key]?.stringValue }

    /// The line an expanded row shows when its call kept nothing.
    static var keptNoneLine: String { ToolCatalogue.shared.kept.none }

    /// Whether the chip opens onto its kept input: an MCP or extension call
    /// (a script opens onto its code; typed calls name everything in the chip)
    /// with something the header does not already show (`headerWhole`: the
    /// header shows its detail uncut at this width), or that kept nothing (it
    /// opens onto the calm none line).
    func opensOntoKeptInput(headerWhole: Bool) -> Bool {
        guard (tag == "unknown" || tag == "mcp") && !isScript else { return false }
        return keptLines.isEmpty || !shownLines(headerWhole: headerWhole).isEmpty
    }

    /// What a typed call's expanded row shows (tool_kept.rs `typed_text`, on
    /// the shared vector's `typed`): its typed fields as one text — the
    /// command, the path, "pattern in path", the URL, the query, or the
    /// plan's items one per line. nil for an unknown or MCP call (its row
    /// shows `keptLines`).
    var typedText: String? {
        switch tag {
        case "exec": return string("command") ?? ""
        case "readFile", "editFile": return string("path") ?? ""
        case "writeFile":
            let path = string("path") ?? ""
            return string("content").map { "\(path)\n\($0)" } ?? path
        case "applyPatch": return string("path") ?? "workspace"
        case "search":
            let pattern = string("pattern") ?? ""
            return string("path").map { "\(pattern) in \($0)" } ?? pattern
        case "glob": return string("pattern") ?? ""
        case "webFetch":
            let url = string("url") ?? ""
            return string("prompt").map { "\(url)\n\($0)" } ?? url
        case "webSearch": return string("query") ?? ""
        case "todo":
            let items = fields["items"] as? [AnyHashable] ?? []
            return items.compactMap { item -> String? in
                guard let item = item as? [String: AnyHashable] else { return nil }
                let done = (item["done"] as? Bool) == true
                return "\(done ? "[x]" : "[ ]") \(item["text"] as? String ?? "")"
            }
            .joined(separator: "\n")
        default: return nil
        }
    }

    /// Whether a typed chip opens onto its typed text (rows/tools.rs
    /// `call_block`): it has one, and the header doesn't already show it
    /// whole (`headerShows`) — a command or path the header cuts at this
    /// width, a search's folder, a plan's items.
    func opensOntoTypedText(headerWhole: Bool) -> Bool {
        guard !isScript, let text = typedText?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty
        else { return false }
        return !headerShows(text, headerWhole: headerWhole)
    }

    /// The chip header's one-line detail, as the rule compares it.
    private var headerDetail: String {
        chipDetail.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    /// Whether a header with room for `chars` chars of its detail shows it
    /// whole (tool_kept.rs `header_whole`). The row measures its own header
    /// (`ToolChipRow`); this budget answers only until it has.
    func headerWhole(chars: Int) -> Bool {
        let detail = headerDetail
        return !detail.isEmpty && detail.unicodeScalars.count <= chars
    }

    /// `headerWhole` at a width class's budget (`kept.headerChars`).
    func headerWhole(widthClass: String) -> Bool {
        headerWhole(chars: ToolCatalogue.shared.kept.headerBudget(widthClass))
    }

    /// Whether the chip header already shows `text` (tool_kept.rs
    /// `header_shows`): it equals the header's one-line detail and the header
    /// shows that detail whole (`headerWhole`), or it heads the label
    /// (`labelHead`); a detail the header cuts with its ellipsis stays in the
    /// expansion.
    func headerShows(_ text: String, headerWhole: Bool) -> Bool {
        let detail = headerDetail
        // Or the text that heads the label (`linear · MCP tool`).
        return (headerWhole && !detail.isEmpty && text == detail) || labelHead == text
    }

    /// The lines the expanded row shows (tool_kept.rs `shown_lines`):
    /// `keptLines` without the one the chip header already shows whole.
    func shownLines(headerWhole: Bool) -> [KeptLine] {
        keptLines.filter { !headerShows($0.text, headerWhole: headerWhole) }
    }

    /// The expanded row's lines (tool_kept.rs `kept_lines`): each kept field
    /// as label + text in its row's order, a list one item per line, an
    /// object or a list of objects as its own fields' lines, MCP arguments by
    /// name in key order. Empty when the call kept nothing.
    var keptLines: [KeptLine] {
        var lines: [KeptLine] = []
        let catalogue = ToolCatalogue.shared
        switch tag {
        case "mcp":
            var object: [String: KeptValue] = [:]
            if let server = string("server") { object["server"] = .string(server) }
            if let tool = string("tool") { object["tool"] = .string(tool) }
            if !input.isEmpty { object["input"] = .object(input) }
            if let row = catalogue.row(key: toolDisplay.row) {
                Self.specLines(row.keep ?? [], object, &lines)
            }
        case "unknown":
            if let row = catalogue.row(key: toolDisplay.row) {
                Self.specLines(row.keep ?? [], input, &lines)
            } else if ToolCatalogue.split(string("name") ?? "").viaMcp {
                Self.argsLines(input, &lines)
            }
        default:
            break
        }
        return lines
    }

    private static func argsLines(_ object: [String: KeptValue], _ lines: inout [KeptLine]) {
        for key in object.keys.sorted() {
            let text = object[key]!.scalarText
            if !text.isEmpty { lines.append(KeptLine(label: key, text: text)) }
        }
    }

    private static func specLines(
        _ specs: [ToolCatalogue.KeepSpec], _ object: [String: KeptValue], _ lines: inout [KeptLine]
    ) {
        for spec in specs {
            guard let value = object[spec.field] else { continue }
            switch (spec.type ?? "text", value) {
            case ("args", .object(let inner)):
                argsLines(inner, &lines)
            case ("object", .object(let inner)):
                specLines(spec.keep ?? [], inner, &lines)
            case ("list", .list(let items)) where !(spec.keep ?? []).isEmpty:
                for case .object(let inner) in items { specLines(spec.keep ?? [], inner, &lines) }
            case ("list", .list(let items)):
                let texts = items.map(\.scalarText).filter { !$0.isEmpty }
                if !texts.isEmpty { lines.append(KeptLine(label: spec.label, text: texts.joined(separator: "\n"))) }
            case ("args", _), ("object", _), ("list", _):
                continue
            default:
                let text = value.scalarText
                if !text.isEmpty { lines.append(KeptLine(label: spec.label, text: text)) }
            }
        }
    }
}
