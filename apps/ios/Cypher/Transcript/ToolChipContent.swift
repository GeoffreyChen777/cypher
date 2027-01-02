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

    var isScript: Bool { tag == "unknown" && string("name") == Self.codemodeTool }
    var isToolSearch: Bool { tag == "unknown" && string("name") == Self.toolSearchTool }
    var isWaitTool: Bool { toolDisplay.row == "wait" }

    /// Compact, privacy-safe right-hand live progress text for an in-flight
    /// `wait` chip (`"<elapsed> · check #<N>"`), matching `tool_chips.rs`
    /// `wait_live_progress`.
    var waitLiveProgress: String? {
        guard isWaitTool else { return nil }
        return Self.parseWaitLiveProgress(progress)
    }

    private static func isValidWaitDurationToken(_ token: String) -> Bool {
        !token.isEmpty && token.utf8.count <= 24
            && token.utf8.allSatisfy { b in
                (b >= 0x30 && b <= 0x39)
                    || b == UInt8(ascii: "s")
                    || b == UInt8(ascii: "m")
                    || b == UInt8(ascii: "h")
                    || b == UInt8(ascii: " ")
            }
    }

    static func parseWaitLiveProgress(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let firstLine =
            raw.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).first
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) } ?? ""
        guard !firstLine.isEmpty, firstLine.utf8.count <= 240 else { return nil }
        let prefix = "Waiting · "
        guard firstLine.hasPrefix(prefix) else { return nil }
        let rest = firstLine.dropFirst(prefix.count)
        guard let sep = rest.range(of: " · ", options: .backwards) else { return nil }
        let status = rest[sep.upperBound...]
        if let checkSep = status.range(of: " (check #"), status.hasSuffix(")") {
            let elapsed = String(status[..<checkSep.lowerBound])
            let checkDigits = String(status[checkSep.upperBound..<status.index(before: status.endIndex)])
            guard isValidWaitDurationToken(elapsed), let checks = UInt64(checkDigits), checks > 0 else {
                return nil
            }
            return "\(elapsed) · check #\(checks)"
        }
        if let slashSep = status.range(of: " / ") {
            let elapsed = String(status[..<slashSep.lowerBound])
            let total = String(status[slashSep.upperBound...])
            if isValidWaitDurationToken(elapsed), isValidWaitDurationToken(total) {
                return "\(elapsed) / \(total)"
            }
        }
        return nil
    }

    /// The script of a codemode call, when the transcript kept it.
    var script: String? { isScript ? (inputString("code") ?? string("code")) : nil }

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
        case "todo": return TodoChip.text(items: fields["items"])
        default: return catalogueDetail(toolDisplay)
        }
    }

    /// Whether the chip's detail is code, a command, a path, a pattern, a URL
    /// or a `codemode` script (`tool_chips.rs` `tool_param_is_code`), rendered
    /// in monospace to separate tool actions from prose thoughts.
    var chipDetailIsCode: Bool {
        if botToolKind != nil { return false }
        if isScript { return true }
        switch tag {
        case "exec", "readFile", "writeFile", "editFile", "applyPatch", "search", "glob", "webFetch":
            return true
        default:
            return false
        }
    }

    /// The SF Symbol of the call's catalogue icon.
    var chipSymbol: String { ToolCatalogue.shared.icon(toolDisplay.icon).sfSymbol }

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

    private static func isJSIdent(_ b: UInt8) -> Bool {
        (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A)
            || b == UInt8(ascii: "_") || b == UInt8(ascii: "$")
    }

    private static func singleLine(_ text: String) -> String {
        text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    /// view.rs `script_tools`: the tools a script calls, in order of first
    /// use — `tools.read(…)` and `tools["read"](…)`, an MCP tool by its tool
    /// name. Read off the source, so this names what the script is about;
    /// the nested chips under it say what actually ran.
    static func scriptTools(_ code: String) -> [String] {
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
            if start > 0, isJSIdent(bytes[start - 1]) || bytes[start - 1] == UInt8(ascii: ".") { continue }
            guard end < bytes.count else { continue }
            var name = ""
            if bytes[end] == UInt8(ascii: ".") {
                var stop = end + 1
                while stop < bytes.count, isJSIdent(bytes[stop]) { stop += 1 }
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

    /// Decode a JS string literal (`"..."`, `'...'`, or `` `...` ``) starting
    /// at `start` (the opening quote). Mirrors `tool_chips.rs` `parse_js_string`.
    private static func parseJSString(
        _ bytes: [UInt8], from start: Int
    ) -> (text: String, next: Int, hasInterpolation: Bool)? {
        guard start < bytes.count else { return nil }
        let quote = bytes[start]
        guard quote == UInt8(ascii: "\"") || quote == UInt8(ascii: "'") || quote == UInt8(ascii: "`") else {
            return nil
        }
        var i = start + 1
        var out: [UInt8] = []
        var hasInterpolation = false
        while i < bytes.count {
            let b = bytes[i]
            if b == quote {
                return (String(decoding: out, as: UTF8.self), i + 1, hasInterpolation)
            }
            if b == UInt8(ascii: "\\") {
                i += 1
                guard i < bytes.count else { return nil }
                let esc = bytes[i]
                i += 1
                switch esc {
                case UInt8(ascii: "n"): out.append(UInt8(ascii: "\n"))
                case UInt8(ascii: "r"): out.append(UInt8(ascii: "\r"))
                case UInt8(ascii: "t"): out.append(UInt8(ascii: "\t"))
                case UInt8(ascii: "\\"), UInt8(ascii: "\""), UInt8(ascii: "'"), UInt8(ascii: "`"), UInt8(ascii: "$"):
                    out.append(esc)
                case UInt8(ascii: "\n"):
                    break
                case UInt8(ascii: "\r"):
                    if i < bytes.count, bytes[i] == UInt8(ascii: "\n") { i += 1 }
                default:
                    out.append(esc)
                }
                continue
            }
            if quote == UInt8(ascii: "`"), b == UInt8(ascii: "$"), i + 1 < bytes.count,
                bytes[i + 1] == UInt8(ascii: "{")
            {
                hasInterpolation = true
                i += 2
                var depth = 1
                while i < bytes.count, depth > 0 {
                    switch bytes[i] {
                    case UInt8(ascii: "{"):
                        depth += 1
                        i += 1
                    case UInt8(ascii: "}"):
                        depth -= 1
                        i += 1
                    case UInt8(ascii: "\""), UInt8(ascii: "'"), UInt8(ascii: "`"):
                        guard let nested = parseJSString(bytes, from: i) else { return nil }
                        i = nested.next
                    default:
                        i += 1
                    }
                }
                continue
            }
            out.append(b)
            i += 1
        }
        return nil
    }

    private static func isASCIIWhitespace(_ b: UInt8) -> Bool {
        b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D || b == 0x0C || b == 0x0B
    }

    private static func parseColonCommandValue(_ bytes: [UInt8], from start: Int) -> String? {
        var i = start
        while i < bytes.count, isASCIIWhitespace(bytes[i]) { i += 1 }
        guard i < bytes.count, bytes[i] == UInt8(ascii: ":") else { return nil }
        i += 1
        while i < bytes.count, isASCIIWhitespace(bytes[i]) { i += 1 }
        guard let parsed = parseJSString(bytes, from: i), !parsed.hasInterpolation else { return nil }
        let firstLine = parsed.text
            .split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty }
        guard let firstLine else { return nil }
        let collapsed = singleLine(firstLine)
        return collapsed.isEmpty ? nil : collapsed
    }

    private static func extractCommandProp(_ bytes: [UInt8], from start: Int) -> String? {
        var i = start
        var parenDepth = 1
        var braceDepth = 0
        var expectKey = false
        while i < bytes.count, parenDepth > 0 {
            let b = bytes[i]
            if isASCIIWhitespace(b) {
                i += 1
                continue
            }
            if b == UInt8(ascii: "/"), i + 1 < bytes.count, bytes[i + 1] == UInt8(ascii: "/") {
                i += 2
                while i < bytes.count, bytes[i] != UInt8(ascii: "\n") { i += 1 }
                continue
            }
            if b == UInt8(ascii: "/"), i + 1 < bytes.count, bytes[i + 1] == UInt8(ascii: "*") {
                i += 2
                while i + 1 < bytes.count, !(bytes[i] == UInt8(ascii: "*") && bytes[i + 1] == UInt8(ascii: "/")) {
                    i += 1
                }
                i = min(i + 2, bytes.count)
                continue
            }
            switch b {
            case UInt8(ascii: "("):
                parenDepth += 1
                expectKey = false
                i += 1
            case UInt8(ascii: ")"):
                parenDepth -= 1
                expectKey = false
                i += 1
            case UInt8(ascii: "{"):
                braceDepth += 1
                expectKey = braceDepth == 1
                i += 1
            case UInt8(ascii: "}"):
                braceDepth = max(0, braceDepth - 1)
                expectKey = false
                i += 1
            case UInt8(ascii: ","):
                if braceDepth == 1 { expectKey = true }
                i += 1
            case UInt8(ascii: "\""), UInt8(ascii: "'"), UInt8(ascii: "`"):
                let wasExpectKey = expectKey
                expectKey = false
                guard let parsed = parseJSString(bytes, from: i) else { return nil }
                i = parsed.next
                if braceDepth == 1, wasExpectKey, b != UInt8(ascii: "`"), parsed.text == "command",
                    let cmd = parseColonCommandValue(bytes, from: i)
                {
                    return cmd
                }
            default:
                if isJSIdent(b) {
                    let wasExpectKey = expectKey
                    expectKey = false
                    let identStart = i
                    while i < bytes.count, isJSIdent(bytes[i]) { i += 1 }
                    if braceDepth == 1, wasExpectKey,
                        String(decoding: bytes[identStart..<i], as: UTF8.self) == "command",
                        let cmd = parseColonCommandValue(bytes, from: i)
                    {
                        return cmd
                    }
                } else {
                    expectKey = false
                    i += 1
                }
            }
        }
        return nil
    }

    /// Mirrors `tool_chips.rs` `extract_bash_command`: first literal `command:`
    /// property inside a `tools.bash(...)` or `tools["bash"](...)` call.
    private static func extractBashCommand(_ code: String) -> String? {
        let bytes = Array(code.utf8)
        let global = Array("tools".utf8)
        let dotBash = Array(".bash".utf8)
        let bashBytes = Array("bash".utf8)
        let quotes: [UInt8] = [UInt8(ascii: "\""), UInt8(ascii: "'"), UInt8(ascii: "`")]
        var at = 0
        while at + global.count <= bytes.count {
            guard bytes[at..<at + global.count].elementsEqual(global) else {
                at += 1
                continue
            }
            let start = at
            let end = at + global.count
            at = end
            if start > 0, isJSIdent(bytes[start - 1]) || bytes[start - 1] == UInt8(ascii: ".") { continue }
            var afterBash: Int?
            if end + dotBash.count <= bytes.count, bytes[end..<end + dotBash.count].elementsEqual(dotBash) {
                let pos = end + dotBash.count
                if pos == bytes.count || !isJSIdent(bytes[pos]) {
                    afterBash = pos
                }
            } else if end + 2 + bashBytes.count + 2 <= bytes.count,
                bytes[end] == UInt8(ascii: "["),
                quotes.contains(bytes[end + 1])
            {
                let quote = bytes[end + 1]
                let nameStart = end + 2
                let nameEnd = nameStart + bashBytes.count
                if bytes[nameStart..<nameEnd].elementsEqual(bashBytes),
                    bytes[nameEnd] == quote,
                    bytes[nameEnd + 1] == UInt8(ascii: "]")
                {
                    afterBash = nameEnd + 2
                }
            }
            guard var i = afterBash else { continue }
            while i < bytes.count, isASCIIWhitespace(bytes[i]) { i += 1 }
            guard i < bytes.count, bytes[i] == UInt8(ascii: "(") else { continue }
            i += 1
            if let cmd = extractCommandProp(bytes, from: i) {
                return cmd
            }
        }
        return nil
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

    /// view.rs `script_summary`: a script chip's one-line detail —
    /// 1. leading descriptive `//` comment (skipping blank lines and `// @options:`),
    /// 2. literal `command:` of a single-`bash` script,
    /// 3. the tools it calls,
    /// 4. else its first non-options line of code.
    static func scriptSummary(_ code: String) -> String {
        let firstLine = code.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty && !$0.hasPrefix("// @options:") }
        if let line = firstLine, line.hasPrefix("//") {
            let comment = singleLine(String(line.drop(while: { $0 == "/" })))
            if !comment.isEmpty { return comment }
        }
        let tools = scriptTools(code)
        if tools == ["bash"], let command = extractBashCommand(code) {
            return command
        }
        if !tools.isEmpty { return tools.joined(separator: ", ") }
        return firstLine.map(singleLine) ?? ""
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
