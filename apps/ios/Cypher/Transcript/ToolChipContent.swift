// Tool chip content (transcript.rs tool_chip_content_raw): the verb, target
// and detail a tool call renders as.

import Foundation

// MARK: - Tool chip content (transcript.rs tool_chip_content_raw)

extension RenderToolCall {
    /// Pi's `codemode` tool: instead of calling tools one at a time, the
    /// model writes a JavaScript script that calls them (`await
    /// tools.read({…})`), and Pi reports each call the script makes as a tool
    /// call of its own (view.rs CODEMODE_TOOL).
    static let codemodeTool = "codemode"
    /// Pi's `tool_search`: finds and loads tools the model wasn't shown up
    /// front (view.rs TOOL_SEARCH_TOOL).
    static let toolSearchTool = "tool_search"

    /// The input field the doc keeps for an extension tool, if any: a
    /// codemode call's script and a tool_search's query.
    static func keptInputField(_ name: String) -> String? {
        switch name {
        case codemodeTool: return "code"
        case toolSearchTool: return "query"
        // The workspace tools whose chip names what they were about.
        case "record_decision": return "decision"
        case "list_decisions": return "query"
        case "finish_topic": return "title"
        default: return nil
        }
    }

    var isScript: Bool { tag == "unknown" && string("name") == Self.codemodeTool }
    var isToolSearch: Bool { tag == "unknown" && string("name") == Self.toolSearchTool }

    /// The script of a codemode call, when the transcript kept it.
    var script: String? { isScript ? string("code") : nil }

    /// The chip's label: the tool catalogue's (protocol/vectors/tool-display-v1.json).
    var chipLabel: String { toolDisplay.label }

    /// The chip's one-line detail (view.rs `tool_chip_content`).
    var chipDetail: String {
        if let bot = botChipDetail { return bot }
        if isScript { return script.map(Self.scriptSummary) ?? "" }
        switch tag {
        case "exec": return string("command") ?? ""
        case "readFile", "writeFile", "editFile": return shortPath(string("path") ?? "")
        case "applyPatch": return string("path") ?? "workspace"
        case "search":
            let pattern = string("pattern") ?? ""
            return string("path").map { "\(pattern) in \($0)" } ?? pattern
        case "glob": return string("pattern") ?? ""
        case "webFetch": return string("url") ?? ""
        case "webSearch": return string("query") ?? ""
        case "todo":
            guard let total = fields[Self.todoTotalField] as? Int64 else { return "" }
            return "\(fields[Self.todoDoneField] as? Int64 ?? 0)/\(total) done"
        default: return catalogueDetail(toolDisplay)
        }
    }

    /// The SF Symbol of the call's catalogue icon.
    var chipSymbol: String { ToolCatalogue.shared.icon(toolDisplay.icon).sfSymbol }

    /// A todo call's item counts, read off its items when decoded
    /// (SessionStore), for the "1/2 done" detail.
    static let todoDoneField = "doneCount"
    static let todoTotalField = "itemCount"

    /// The image a call read or wrote (Pi's `read` of a png, a screenshot
    /// saved to a file), which its row shows as a thumbnail. The transcript
    /// keeps no tool result's image bytes, so the file is read again from
    /// the host.
    var imagePath: String? {
        guard tag == "readFile" || tag == "writeFile", let path = string("path"),
            case .local = ImageSource.classify(path, ImageSource.Context(roots: ["/"]))
        else { return nil }
        return path
    }

    private func shortPath(_ path: String) -> String {
        let comps = path.split(separator: "/")
        guard comps.count > 2 else { return path }
        return comps.suffix(2).joined(separator: "/")
    }

    /// view.rs `script_tools`: the tools a script calls, in order of first
    /// use — `tools.read(…)` and `tools["read"](…)`, an MCP tool by its tool
    /// name. Read off the source, so this names what the script is about;
    /// the nested chips under it say what actually ran.
    static func scriptTools(_ code: String) -> [String] {
        func ident(_ b: UInt8) -> Bool {
            (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A)
                || b == UInt8(ascii: "_") || b == UInt8(ascii: "$")
        }
        let bytes = Array(code.utf8)
        let global = Array("tools".utf8)
        let quotes: [UInt8] = [UInt8(ascii: "\""), UInt8(ascii: "'"), UInt8(ascii: "`")]
        var names: [String] = []
        var at = 0
        while at + global.count <= bytes.count {
            guard bytes[at..<at + global.count].elementsEqual(global) else {
                at += 1
                continue
            }
            let start = at
            let end = at + global.count
            at = end
            // `ALL_TOOLS`, `myTools.x` and `x.tools.y` are not the global.
            if start > 0, ident(bytes[start - 1]) || bytes[start - 1] == UInt8(ascii: ".") { continue }
            guard end < bytes.count else { continue }
            var name = ""
            if bytes[end] == UInt8(ascii: ".") {
                var stop = end + 1
                while stop < bytes.count, ident(bytes[stop]) { stop += 1 }
                name = String(decoding: bytes[(end + 1)..<stop], as: UTF8.self)
            } else if bytes[end] == UInt8(ascii: "["), end + 1 < bytes.count, quotes.contains(bytes[end + 1]),
                let close = bytes[(end + 2)...].firstIndex(of: bytes[end + 1])
            {
                name = String(decoding: bytes[(end + 2)..<close], as: UTF8.self)
            }
            guard !name.isEmpty else { continue }
            let shown = mcpToolLabel(name) ?? name
            if !names.contains(shown) { names.append(shown) }
        }
        return names
    }

    /// The tool part of a Pi MCP tool name (`mcp__{server}__{tool}`). A
    /// script only carries Pi's sanitized server name; the nested MCP chips
    /// name the server as configured, so the summary leaves it to them.
    private static func mcpToolLabel(_ name: String) -> String? {
        guard name.hasPrefix("mcp__") else { return nil }
        let rest = name.dropFirst("mcp__".count)
        guard let split = rest.range(of: "__") else { return nil }
        let server = rest[..<split.lowerBound]
        let tool = rest[split.upperBound...]
        return server.isEmpty || tool.isEmpty ? nil : String(tool)
    }

    /// view.rs `script_summary`: a script chip's one-line detail — the tools
    /// it calls, else its first line of code (the `// @options:` header is
    /// configuration, not content).
    static func scriptSummary(_ code: String) -> String {
        let tools = scriptTools(code)
        if !tools.isEmpty { return tools.joined(separator: ", ") }
        return code.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty && !$0.hasPrefix("// @options:") } ?? ""
    }

    /// transcript.rs `SCRIPT_DETAIL_MAX_LINES`: a script gets more room than a
    /// command's echo before the counted tail.
    static let scriptBodyMaxLines = 80

    /// transcript.rs `call_block` for a script: the code itself, without the
    /// blank lines around it (a model's script routinely opens with a
    /// newline), capped at `scriptBodyMaxLines` with the rest counted.
    static func scriptBody(_ code: String) -> (code: String, truncatedBy: Int)? {
        var lines = code.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .drop(while: { $0.trimmingCharacters(in: .whitespaces).isEmpty })
            .map(String.init)
        while lines.last?.trimmingCharacters(in: .whitespaces).isEmpty == true { lines.removeLast() }
        guard !lines.isEmpty else { return nil }
        let truncatedBy = max(lines.count - scriptBodyMaxLines, 0)
        return (lines.prefix(scriptBodyMaxLines).joined(separator: "\n"), truncatedBy)
    }
}
