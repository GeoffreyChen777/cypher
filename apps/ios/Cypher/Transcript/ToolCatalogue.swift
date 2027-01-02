// The tool catalogue (crates/proto/src/view/tool_catalogue.rs): how every tool
// call is named, drawn and counted, read from protocol/vectors/tool-display-v1.json
// (carried verbatim as ToolCatalogueData.json) so the phone names a tool exactly
// as the desktop does. A name no row has is humanised, never shown raw.

import Foundation

struct ToolCatalogue: Decodable {
    struct Icon: Decodable {
        let id: String
        let desktop: String
        let sfSymbol: String
    }

    struct Group: Decodable {
        let id: String
        let verb: String
        let one: String
        let many: String
        let icon: String
        let distinctBy: String?
    }

    struct Row: Decodable {
        let key: String
        let kind: String?
        let names: [String]?
        let commands: [String]?
        let label: String?
        let icon: String
        let detail: String?
        /// A kept field whose text heads the label, `<text> · <label>`
        /// (tool_catalogue.rs `ToolRow::label_with`).
        let labelWith: String?
        let group: String
        /// The input fields a call of this row keeps in the chat doc, in the
        /// order its expanded row shows them (tool_kept.rs).
        let keep: [KeepSpec]?
    }

    /// One kept field (tool_kept.rs `KeepSpec`): the phone reads only what
    /// names and shapes the lines; the host applies the rest.
    struct KeepSpec: Decodable {
        let field: String
        let label: String
        let from: [String]?
        let type: String?
        let keep: [KeepSpec]?

        /// The input names it is read from: the kept name, then `from`.
        var names: [String] { [field] + (from ?? []).filter { $0 != field } }
    }

    /// The catalogue's `kept` section: the line a row that kept nothing
    /// shows, and per header width class how many chars of its detail a chip
    /// header shows whole (`desktop`, `compact`; tool_kept.rs `KeptRules`).
    struct Kept: Decodable {
        /// An iPhone in portrait: the budget a tool row uses until it has
        /// measured its own header (tool_kept.rs `COMPACT_HEADER`).
        static let compactHeader = "compact"
        /// The desktop's header (tool_kept.rs `DESKTOP_HEADER`).
        static let desktopHeader = "desktop"

        let none: String
        let headerChars: [String: Int]

        /// A width class's budget; 0 (nothing shown whole) for a class the
        /// table does not name, so the expansion repeats rather than hides.
        func headerBudget(_ widthClass: String) -> Int { headerChars[widthClass] ?? 0 }
    }

    struct FallbackCase: Decodable {
        let name: String
        let label: String
        let detail: String
        let icon: String
    }

    struct Fallback: Decodable {
        let icon: String
        let group: String
        let label: String
        let cases: [FallbackCase]
    }

    let icons: [Icon]
    let groups: [Group]
    let tools: [Row]
    let fallback: Fallback
    let kept: Kept

    // The data is generated from the vector and tested to parse.
    static let shared: ToolCatalogue = try! JSONDecoder().decode(
        ToolCatalogue.self, from: Data(ToolCatalogueData.json.utf8))

    /// What a call shows as: its row (when one matched), label, icon id,
    /// summary group and the MCP server its name carried.
    struct Display: Equatable {
        let row: String?
        let label: String
        let icon: String
        let group: String
        let server: String?
    }

    func icon(_ id: String) -> Icon {
        icons.first { $0.id == id } ?? icons.first { $0.id == fallback.icon }!
    }

    func group(_ id: String) -> Group? { groups.first { $0.id == id } }

    /// A group's count words ("1 subagent", "3 subagents"), so a count shown
    /// outside a summary line agrees in number (view `group_count`).
    func count(_ id: String, _ n: Int) -> String? {
        group(id).map { n == 1 ? $0.one : $0.many.replacingOccurrences(of: "{n}", with: "\(n)") }
    }

    func row(key: String?) -> Row? { key.flatMap { key in tools.first { $0.key == key } } }

    /// A tool name with Cypher's and MCP's prefixes taken off (tool_catalogue.rs
    /// `split_tool_name`).
    static func split(_ name: String) -> (name: String, server: String?, viaMcp: Bool) {
        for own in ["mcp__cypher__", "mcp_cypher-antigravity_cypher_", "mcp_cypher_"]
        where name.hasPrefix(own) && name.count > own.count {
            return (String(name.dropFirst(own.count)), nil, false)
        }
        if name.hasPrefix("mcp__") {
            let rest = String(name.dropFirst("mcp__".count))
            if let range = rest.range(of: "__") {
                let server = String(rest[..<range.lowerBound])
                let tool = String(rest[range.upperBound...])
                if !server.isEmpty && !tool.isEmpty { return (tool, server, true) }
            }
            return (rest, nil, true)
        }
        if name.hasPrefix("mcp_") && name.count > "mcp_".count {
            return (String(name.dropFirst("mcp_".count)), nil, true)
        }
        return (name, nil, false)
    }

    /// A tool name as words (tool_catalogue.rs `humanize_tool_name`):
    /// separators and camelCase boundaries split it, every word lower-case,
    /// the first letter upper-case; `Tool` when nothing is left.
    func humanize(_ name: String) -> String {
        var words: [String] = []
        for chunk in name.split(whereSeparator: { !($0.isLetter || $0.isNumber) }) {
            let chars = Array(chunk)
            var word = ""
            for (ix, c) in chars.enumerated() {
                if ix > 0 && c.isUppercase {
                    let prev = chars[ix - 1]
                    let nextLower = ix + 1 < chars.count && chars[ix + 1].isLowercase
                    if prev.isLowercase || prev.isNumber || (prev.isUppercase && nextLower) {
                        words.append(word)
                        word = ""
                    }
                }
                word.append(c)
            }
            if !word.isEmpty { words.append(word) }
        }
        let text = words.filter { !$0.isEmpty }.map { $0.lowercased() }.joined(separator: " ")
        guard let first = text.first else { return fallback.label }
        return first.uppercased() + text.dropFirst()
    }

    private func row(forName name: String, command: String?) -> Row? {
        let rows = tools.filter { $0.kind == nil && ($0.names ?? []).contains(name) }
        if let command, let row = rows.first(where: { ($0.commands ?? []).contains(command) }) { return row }
        return rows.first { ($0.commands ?? []).isEmpty }
    }

    /// How a call of kind `tag` shows (tool_catalogue.rs `tool_display`):
    /// `name` an `unknown` call's name, `mcpTool`/`server` an `mcp` call's.
    func display(tag: String, name: String?, command: String?, mcpTool: String?, server: String?) -> Display {
        switch tag {
        case "unknown":
            let split = Self.split(name ?? "")
            if let row = row(forName: split.name, command: command) {
                let label = (row.label ?? "").isEmpty ? humanize(split.name) : row.label!
                return Display(row: row.key, label: label, icon: row.icon, group: row.group, server: split.server)
            }
            return Display(
                row: nil, label: humanize(split.name), icon: split.viaMcp ? "mcp" : fallback.icon,
                group: fallback.group, server: split.server)
        case "mcp":
            let label = humanize(mcpTool ?? "")
            if let row = tools.first(where: { $0.kind == tag }) {
                return Display(row: row.key, label: label, icon: row.icon, group: row.group, server: server)
            }
            return Display(row: nil, label: label, icon: "mcp", group: fallback.group, server: server)
        default:
            if let row = tools.first(where: { $0.kind == tag }) {
                return Display(row: row.key, label: row.label ?? tag, icon: row.icon, group: row.group, server: nil)
            }
            return Display(row: nil, label: humanize(tag), icon: fallback.icon, group: fallback.group, server: nil)
        }
    }

    /// A run's summary segments from per-group counts (tool_catalogue.rs
    /// `group_segments`): in the catalogue's group order, adjacent segments
    /// sharing a verb merged ("ran 2 commands and 1 script").
    func segments(_ counts: [String: Int]) -> [String] {
        var runs: [(verb: String, words: [String])] = []
        for group in groups {
            guard let n = counts[group.id], n > 0 else { continue }
            let words = n == 1 ? group.one : group.many.replacingOccurrences(of: "{n}", with: "\(n)")
            if let last = runs.last, last.verb == group.verb {
                runs[runs.count - 1].words.append(words)
            } else {
                runs.append((group.verb, [words]))
            }
        }
        return runs.map { run in
            let joined =
                run.words.count > 1
                ? run.words.dropLast().joined(separator: ", ") + " and " + run.words.last!
                : run.words.joined()
            return "\(run.verb) \(joined)"
        }
    }
}

extension RenderToolCall {
    /// This call's catalogue display; a row's `labelWith` text heads the
    /// label (`linear · MCP tool`, tool_catalogue.rs `tool_display`).
    var toolDisplay: ToolCatalogue.Display {
        let display = rowDisplay
        guard let head = labelHead(display) else { return display }
        return ToolCatalogue.Display(
            row: display.row, label: "\(head) · \(display.label)", icon: display.icon, group: display.group,
            server: display.server)
    }

    /// The display its row gives, before any label head.
    private var rowDisplay: ToolCatalogue.Display {
        ToolCatalogue.shared.display(
            tag: tag, name: string("name"), command: inputString("command") ?? string("command"),
            mcpTool: string("tool"), server: string("server"))
    }

    /// The text that heads the chip label, on one line (tool_catalogue.rs
    /// `label_head`): the row's `labelWith` field when the call carries it.
    var labelHead: String? { labelHead(rowDisplay) }

    private func labelHead(_ display: ToolCatalogue.Display) -> String? {
        guard tag == "unknown", let row = ToolCatalogue.shared.row(key: display.row), let key = row.labelWith,
            let text = keptText(row, key)
        else { return nil }
        return text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    /// A row's kept field `key` as text, read as the doc keeps it or (a call
    /// not yet kept) under any input name it is kept from; nil when blank.
    private func keptText(_ row: ToolCatalogue.Row, _ key: String) -> String? {
        let names = (row.keep ?? []).first { $0.field == key }?.names ?? [key]
        let raw = names.lazy.compactMap { inputString($0) }.first ?? string(key)
        guard let value = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty else { return nil }
        return value
    }

    /// The detail a catalogue row names for an `unknown` or `mcp` call: its
    /// `detail` field when the call carries it, else the MCP server its name
    /// carried (tool_catalogue.rs `catalogue_detail`).
    func catalogueDetail(_ display: ToolCatalogue.Display) -> String {
        // The detail is one of the row's kept fields: read it as the doc keeps
        // it, or (a call not yet kept) under any input name it is kept from.
        if tag == "unknown", let row = ToolCatalogue.shared.row(key: display.row), let key = row.detail,
            let value = keptText(row, key)
        {
            return value
        }
        return display.server ?? ""
    }
}
