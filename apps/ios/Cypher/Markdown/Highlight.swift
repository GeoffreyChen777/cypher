// Line-by-line syntax tokenizer for iOS code blocks (the desktop highlights with tree-sitter in crates/syntax).
//
// Paint-only: tokens recolor text runs on the same mono font, so highlighting
// can never change layout. Lines tokenize independently with a small carry
// state for block comments / multiline strings / HTML embedded blocks, which
// lets code blocks render line-per-row and lets highlighting arrive
// asynchronously without reflow.

import Foundation

enum TokenClass: Hashable {
    case keyword
    case attribute
    case stringLit
    case comment
    case number
}

/// A classified span within a single line (character offsets).
struct TokenSpan: Hashable {
    var range: Range<Int>
    var cls: TokenClass
}

enum HighlightLanguage: String {
    case rust, javascript, python, go, json, bash, toml, markdown, swift, html, css

    static func forTag(_ tag: String?) -> HighlightLanguage? {
        guard let tag = tag?.lowercased() else { return nil }
        switch tag {
        case "rust", "rs": return .rust
        case "js", "jsx", "ts", "tsx", "javascript", "typescript": return .javascript
        case "py", "python": return .python
        case "go", "golang": return .go
        case "json", "jsonc": return .json
        case "sh", "bash", "zsh", "shell", "console": return .bash
        case "toml": return .toml
        case "md", "markdown": return .markdown
        case "swift": return .swift
        case "html", "htm", "xhtml", "svg", "xml": return .html
        case "css", "scss": return .css
        default: return nil
        }
    }

    var keywords: Set<String> {
        switch self {
        case .rust:
            return [
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop",
                "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
                "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
            ]
        case .javascript:
            return [
                "async", "await", "break", "case", "catch", "class", "const", "continue",
                "default", "delete", "do", "else", "export", "extends", "false", "finally",
                "for", "function", "if", "import", "in", "instanceof", "interface", "let",
                "new", "null", "of", "return", "static", "super", "switch", "this", "throw",
                "true", "try", "type", "typeof", "undefined", "var", "void", "while", "yield",
            ]
        case .python:
            return [
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "False", "finally", "for", "from", "global",
                "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass",
                "raise", "return", "True", "try", "while", "with", "yield",
            ]
        case .go:
            return [
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "false", "for", "func", "go", "goto", "if", "import",
                "interface", "map", "nil", "package", "range", "return", "select", "struct",
                "switch", "true", "type", "var",
            ]
        case .json:
            return ["true", "false", "null"]
        case .bash:
            return [
                "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function",
                "if", "in", "local", "return", "then", "until", "while",
            ]
        case .toml:
            return ["true", "false"]
        case .markdown, .html:
            return []
        case .css:
            return [
                "absolute", "and", "auto", "block", "bold", "both", "center", "currentColor",
                "dark", "ease", "ease-in", "ease-in-out", "ease-out", "fixed", "flex", "from",
                "grid", "hidden", "important", "inherit", "initial", "inline", "inline-block",
                "inline-flex", "italic", "light", "linear", "none", "normal", "not", "nowrap",
                "only", "pointer", "relative", "solid", "sticky", "to", "transparent", "unset",
                "visible", "wrap", "Canvas", "CanvasText",
            ]
        case .swift:
            return [
                "as", "async", "await", "break", "case", "catch", "class", "continue",
                "default", "defer", "do", "else", "enum", "extension", "false", "final",
                "for", "func", "guard", "if", "import", "in", "init", "internal", "is", "let",
                "nil", "private", "protocol", "public", "return", "self", "Self", "static",
                "struct", "switch", "throw", "throws", "true", "try", "var", "where", "while",
            ]
        }
    }

    var lineComment: String? {
        switch self {
        case .rust, .javascript, .go, .swift: return "//"
        case .python, .bash, .toml: return "#"
        case .json, .markdown, .html, .css: return nil
        }
    }

    var blockComment: (open: String, close: String)? {
        switch self {
        case .rust, .javascript, .go, .swift, .css: return ("/*", "*/")
        case .html: return ("<!--", "-->")
        default: return nil
        }
    }

    var multilineString: String? {
        switch self {
        case .python: return "\"\"\""
        default: return nil
        }
    }
}

/// Active inline language block carried across lines inside HTML documents.
enum HTMLEmbeddedBlock: Equatable {
    case none
    case style
    case script
}

/// Carry state across lines (block comments / multiline strings / HTML tags & embedded blocks).
struct LineCarry: Equatable {
    var inBlockComment = false
    var inMultilineString = false
    var inHTMLTag = false
    var pendingHTMLEmbedded: HTMLEmbeddedBlock = .none
    var htmlEmbedded: HTMLEmbeddedBlock = .none
}

enum Highlighter {
    /// Tokenize all lines of a code block. Pure; run off the main actor.
    static func highlight(code: String, language: HighlightLanguage) -> [[TokenSpan]] {
        var carry = LineCarry()
        return code.components(separatedBy: "\n").map { line in
            tokenizeLine(Array(line), language: language, carry: &carry)
        }
    }

    static func tokenizeLine(_ chars: [Character], language lang: HighlightLanguage, carry: inout LineCarry)
        -> [TokenSpan]
    {
        switch lang {
        case .html:
            return tokenizeHTMLLine(chars, carry: &carry)
        case .css:
            return tokenizeCSSLine(chars, carry: &carry)
        default:
            return tokenizeStandardLine(chars, language: lang, carry: &carry)
        }
    }

    // MARK: - Standard code languages

    private static func tokenizeStandardLine(
        _ chars: [Character], language lang: HighlightLanguage, carry: inout LineCarry
    ) -> [TokenSpan] {
        var spans: [TokenSpan] = []
        var i = 0
        let n = chars.count

        // Resume carry state.
        if carry.inBlockComment, let block = lang.blockComment {
            let start = i
            while i < n, !matches(chars, pattern: block.close, at: i) { i += 1 }
            if i < n {
                i += block.close.count
                carry.inBlockComment = false
            } else {
                i = n
            }
            if start < i { spans.append(TokenSpan(range: start..<i, cls: .comment)) }
        } else if carry.inMultilineString, let delim = lang.multilineString {
            let start = i
            while i < n, !matches(chars, pattern: delim, at: i) { i += 1 }
            if i < n {
                i += delim.count
                carry.inMultilineString = false
            } else {
                i = n
            }
            if start < i { spans.append(TokenSpan(range: start..<i, cls: .stringLit)) }
        }

        while i < n {
            let c = chars[i]

            // Comments
            if let block = lang.blockComment, matches(chars, pattern: block.open, at: i) {
                let start = i
                i += block.open.count
                while i < n, !matches(chars, pattern: block.close, at: i) { i += 1 }
                if i < n { i += block.close.count } else { carry.inBlockComment = true }
                spans.append(TokenSpan(range: start..<i, cls: .comment))
                continue
            }
            if let lc = lang.lineComment, matches(chars, pattern: lc, at: i) {
                spans.append(TokenSpan(range: i..<n, cls: .comment))
                i = n
                continue
            }

            // Multiline string open (python triple-quote)
            if let delim = lang.multilineString, matches(chars, pattern: delim, at: i) {
                let start = i
                i += delim.count
                while i < n, !matches(chars, pattern: delim, at: i) { i += 1 }
                if i < n { i += delim.count } else { carry.inMultilineString = true }
                spans.append(TokenSpan(range: start..<i, cls: .stringLit))
                continue
            }

            // Strings
            if c == "\"" || c == "'" || (c == "`" && lang == .javascript) {
                let start = i
                i = scanQuotedString(chars, from: i)
                spans.append(TokenSpan(range: start..<i, cls: .stringLit))
                continue
            }

            // Numbers. ASCII digits only: `isNumber` also accepts 一, ², ½, ①, ٣,
            // which fail `isHexDigit` below and would never advance `i`.
            if c.isASCII, c.isNumber {
                let start = i
                i += 1
                while i < n,
                    chars[i].isHexDigit || chars[i] == "." || chars[i] == "_"
                        || chars[i] == "x" || chars[i] == "o" || chars[i] == "b" || chars[i] == "e"
                {
                    i += 1
                }
                // Guard against identifiers that merely start with a digit-ish tail.
                if start == 0 || !(chars[start - 1].isLetter || chars[start - 1] == "_") {
                    spans.append(TokenSpan(range: start..<i, cls: .number))
                }
                continue
            }

            // Identifiers / keywords
            if c.isLetter || c == "_" {
                let start = i
                while i < n, chars[i].isLetter || chars[i].isNumber || chars[i] == "_" { i += 1 }
                let word = String(chars[start..<i])
                if lang.keywords.contains(word) {
                    spans.append(TokenSpan(range: start..<i, cls: .keyword))
                }
                continue
            }

            i += 1
        }
        return spans
    }

    // MARK: - CSS

    private static func tokenizeCSSLine(_ chars: [Character], carry: inout LineCarry) -> [TokenSpan] {
        var spans: [TokenSpan] = []
        var i = 0
        let n = chars.count

        if carry.inBlockComment {
            let start = i
            while i < n, !matches(chars, pattern: "*/", at: i) { i += 1 }
            if i < n {
                i += 2
                carry.inBlockComment = false
            } else {
                i = n
            }
            if start < i { spans.append(TokenSpan(range: start..<i, cls: .comment)) }
        }

        while i < n {
            let c = chars[i]

            // Block comment `/* ... */`
            if matches(chars, pattern: "/*", at: i) {
                let start = i
                i += 2
                while i < n, !matches(chars, pattern: "*/", at: i) { i += 1 }
                if i < n { i += 2 } else { carry.inBlockComment = true }
                spans.append(TokenSpan(range: start..<i, cls: .comment))
                continue
            }

            // Strings
            if c == "\"" || c == "'" {
                let start = i
                i = scanQuotedString(chars, from: i)
                spans.append(TokenSpan(range: start..<i, cls: .stringLit))
                continue
            }

            // At-rules (`@media`, `@keyframes`, `@import`, …)
            if c == "@", i + 1 < n, isCSSIdentStart(chars[i + 1]) {
                let start = i
                i += 1
                while i < n, isCSSIdentChar(chars[i]) { i += 1 }
                spans.append(TokenSpan(range: start..<i, cls: .keyword))
                continue
            }

            // Hex colors (`#fff`, `#6366f1`, `#8884`) when followed by 3–8 hex digits
            if c == "#", i + 1 < n, isASCIIHex(chars[i + 1]) {
                let start = i
                var j = i + 1
                while j < n, isASCIIHex(chars[j]) { j += 1 }
                let hexLen = j - (i + 1)
                let endsCleanly = j == n || !isCSSIdentChar(chars[j])
                if endsCleanly, hexLen == 3 || hexLen == 4 || hexLen == 6 || hexLen == 8 {
                    spans.append(TokenSpan(range: start..<j, cls: .number))
                    i = j
                    continue
                }
            }

            // Numbers with optional decimal + CSS units (`14px`, `1.5rem`, `100%`, `.7`, `0.2s`)
            if isCSSNumberStart(chars, at: i) {
                let start = i
                if chars[i] == "." {
                    i += 1
                }
                while i < n, isASCIIDigit(chars[i]) { i += 1 }
                if i < n, chars[i] == ".", i + 1 < n, isASCIIDigit(chars[i + 1]) {
                    i += 1
                    while i < n, isASCIIDigit(chars[i]) { i += 1 }
                }
                if i < n, chars[i] == "%" {
                    i += 1
                } else {
                    while i < n, chars[i].isASCII, chars[i].isLetter { i += 1 }
                }
                spans.append(TokenSpan(range: start..<i, cls: .number))
                continue
            }

            // Pseudo-classes / pseudo-elements (`:root`, `:hover`, `::before`)
            if c == ":", i + 1 < n,
                isCSSIdentStart(chars[i + 1]) || (chars[i + 1] == ":" && i + 2 < n && isCSSIdentStart(chars[i + 2]))
            {
                let prevNonSpace = previousNonWhitespace(chars, before: i)
                // Only treat as pseudo-selector at start of line or after selector tokens (not property values like `content:foo`).
                if prevNonSpace == nil || prevNonSpace == "," || prevNonSpace == "{" || prevNonSpace == "}"
                    || prevNonSpace == ";" || prevNonSpace == ")" || prevNonSpace == "]"
                    || (i > 0 && isCSSIdentChar(chars[i - 1]))
                {
                    let start = i
                    i += (chars[i + 1] == ":") ? 2 : 1
                    while i < n, isCSSIdentChar(chars[i]) { i += 1 }
                    spans.append(TokenSpan(range: start..<i, cls: .keyword))
                    continue
                }
            }

            // Identifiers: CSS custom properties (`--bg`), property names (`background-color:`), or keywords.
            if isCSSIdentStart(chars[i])
                || (c == "-" && i + 1 < n && (chars[i + 1] == "-" || isCSSIdentStart(chars[i + 1])))
            {
                let start = i
                i += 1
                while i < n, isCSSIdentChar(chars[i]) { i += 1 }
                let word = String(chars[start..<i])

                if word.hasPrefix("--") {
                    spans.append(TokenSpan(range: start..<i, cls: .attribute))
                    continue
                }

                // Look ahead past spaces for `:` (not `::`) to recognize CSS properties.
                var k = i
                while k < n, chars[k] == " " || chars[k] == "\t" { k += 1 }
                let isProperty =
                    k < n && chars[k] == ":" && (k + 1 >= n || chars[k + 1] != ":")
                    && isCSSPropertyPosition(chars, before: start)
                if isProperty {
                    spans.append(TokenSpan(range: start..<i, cls: .attribute))
                } else if HighlightLanguage.css.keywords.contains(word) {
                    spans.append(TokenSpan(range: start..<i, cls: .keyword))
                }
                continue
            }

            i += 1
        }
        return spans
    }

    // MARK: - HTML / SVG / XML (with embedded `<style>` CSS & `<script>` JS)

    private static func tokenizeHTMLLine(_ chars: [Character], carry: inout LineCarry) -> [TokenSpan] {
        var spans: [TokenSpan] = []
        var i = 0
        let n = chars.count

        while i < n {
            // 1. Inside embedded `<style>` or `<script>` block
            if carry.htmlEmbedded != .none {
                let closeTag = carry.htmlEmbedded == .style ? "</style" : "</script"
                if let closeIndex = findCaseInsensitive(chars, needle: closeTag, from: i) {
                    if closeIndex > i {
                        let sub = Array(chars[i..<closeIndex])
                        let embeddedLang: HighlightLanguage = carry.htmlEmbedded == .style ? .css : .javascript
                        var subCarry = LineCarry(inBlockComment: carry.inBlockComment)
                        let subSpans =
                            embeddedLang == .css
                            ? tokenizeCSSLine(sub, carry: &subCarry)
                            : tokenizeStandardLine(sub, language: .javascript, carry: &subCarry)
                        carry.inBlockComment = subCarry.inBlockComment
                        for span in subSpans {
                            spans.append(
                                TokenSpan(
                                    range: (i + span.range.lowerBound)..<(i + span.range.upperBound), cls: span.cls))
                        }
                    }
                    carry.htmlEmbedded = .none
                    carry.inBlockComment = false
                    i = closeIndex
                    continue
                } else {
                    let sub = Array(chars[i..<n])
                    let embeddedLang: HighlightLanguage = carry.htmlEmbedded == .style ? .css : .javascript
                    var subCarry = LineCarry(inBlockComment: carry.inBlockComment)
                    let subSpans =
                        embeddedLang == .css
                        ? tokenizeCSSLine(sub, carry: &subCarry)
                        : tokenizeStandardLine(sub, language: .javascript, carry: &subCarry)
                    carry.inBlockComment = subCarry.inBlockComment
                    for span in subSpans {
                        spans.append(
                            TokenSpan(range: (i + span.range.lowerBound)..<(i + span.range.upperBound), cls: span.cls))
                    }
                    return spans
                }
            }

            // 2. Inside HTML comment `<!-- ... -->`
            if carry.inBlockComment {
                let start = i
                while i < n, !matches(chars, pattern: "-->", at: i) { i += 1 }
                if i < n {
                    i += 3
                    carry.inBlockComment = false
                } else {
                    i = n
                }
                if start < i { spans.append(TokenSpan(range: start..<i, cls: .comment)) }
                continue
            }

            // 3. Inside an open HTML/SVG tag (`<tag attr="val">`)
            if carry.inHTMLTag {
                let c = chars[i]
                if c == ">" {
                    carry.inHTMLTag = false
                    let selfClosing = i > 0 && chars[i - 1] == "/"
                    if !selfClosing, carry.pendingHTMLEmbedded != .none {
                        carry.htmlEmbedded = carry.pendingHTMLEmbedded
                    }
                    carry.pendingHTMLEmbedded = .none
                    i += 1
                    continue
                }
                if c == "\"" || c == "'" {
                    let start = i
                    i = scanQuotedString(chars, from: i, escapeBackslash: false)
                    spans.append(TokenSpan(range: start..<i, cls: .stringLit))
                    continue
                }
                if isHTMLNameStart(c) {
                    let start = i
                    i += 1
                    while i < n, isHTMLNameChar(chars[i]) { i += 1 }
                    spans.append(TokenSpan(range: start..<i, cls: .attribute))
                    continue
                }
                if c.isASCII, c.isNumber {
                    let start = i
                    i += 1
                    while i < n, (chars[i].isASCII && chars[i].isNumber) || chars[i] == "." { i += 1 }
                    spans.append(TokenSpan(range: start..<i, cls: .number))
                    continue
                }
                i += 1
                continue
            }

            // 4. HTML comment start `<!--`
            if matches(chars, pattern: "<!--", at: i) {
                let start = i
                i += 4
                while i < n, !matches(chars, pattern: "-->", at: i) { i += 1 }
                if i < n {
                    i += 3
                } else {
                    carry.inBlockComment = true
                }
                spans.append(TokenSpan(range: start..<i, cls: .comment))
                continue
            }

            // 5. HTML / SVG tag start `<tag`, `</tag`, `<!doctype`, `<?xml`
            if chars[i] == "<", i + 1 < n {
                let next = chars[i + 1]
                if next == "/" && i + 2 < n && isHTMLNameStart(chars[i + 2]) {
                    i += 2
                    let nameStart = i
                    while i < n, isHTMLNameChar(chars[i]) { i += 1 }
                    spans.append(TokenSpan(range: nameStart..<i, cls: .keyword))
                    carry.inHTMLTag = true
                    carry.pendingHTMLEmbedded = .none
                    continue
                }
                if next == "!" && i + 2 < n && isHTMLNameStart(chars[i + 2]) {
                    let nameStart = i + 1
                    i += 2
                    while i < n, isHTMLNameChar(chars[i]) { i += 1 }
                    spans.append(TokenSpan(range: nameStart..<i, cls: .keyword))
                    carry.inHTMLTag = true
                    carry.pendingHTMLEmbedded = .none
                    continue
                }
                if next == "?" && i + 2 < n && isHTMLNameStart(chars[i + 2]) {
                    let nameStart = i + 1
                    i += 2
                    while i < n, isHTMLNameChar(chars[i]) { i += 1 }
                    spans.append(TokenSpan(range: nameStart..<i, cls: .keyword))
                    carry.inHTMLTag = true
                    carry.pendingHTMLEmbedded = .none
                    continue
                }
                if isHTMLNameStart(next) {
                    i += 1
                    let nameStart = i
                    while i < n, isHTMLNameChar(chars[i]) { i += 1 }
                    let tagName = String(chars[nameStart..<i]).lowercased()
                    spans.append(TokenSpan(range: nameStart..<i, cls: .keyword))
                    carry.inHTMLTag = true
                    if tagName == "style" {
                        carry.pendingHTMLEmbedded = .style
                    } else if tagName == "script" {
                        carry.pendingHTMLEmbedded = .script
                    } else {
                        carry.pendingHTMLEmbedded = .none
                    }
                    continue
                }
            }

            i += 1
        }
        return spans
    }

    // MARK: - Helpers

    private static func matches(_ chars: [Character], pattern: String, at index: Int) -> Bool {
        let p = Array(pattern)
        guard index + p.count <= chars.count else { return false }
        for (k, ch) in p.enumerated() where chars[index + k] != ch { return false }
        return true
    }

    private static func findCaseInsensitive(_ chars: [Character], needle: String, from start: Int) -> Int? {
        let target = Array(needle.lowercased())
        let count = target.count
        guard count > 0, start + count <= chars.count else { return nil }
        for idx in start...(chars.count - count) {
            var matched = true
            for k in 0..<count {
                if chars[idx + k].lowercased() != String(target[k]) {
                    matched = false
                    break
                }
            }
            if matched { return idx }
        }
        return nil
    }

    private static func scanQuotedString(_ chars: [Character], from start: Int, escapeBackslash: Bool = true) -> Int {
        let quote = chars[start]
        var i = start + 1
        let n = chars.count
        while i < n {
            if escapeBackslash, chars[i] == "\\" {
                i += min(2, n - i)
                continue
            }
            if chars[i] == quote {
                return i + 1
            }
            i += 1
        }
        return n
    }

    private static func isASCIIDigit(_ c: Character) -> Bool {
        c.isASCII && c.isNumber
    }

    private static func isASCIIHex(_ c: Character) -> Bool {
        c.isASCII && c.isHexDigit
    }

    private static func isHTMLNameStart(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c == "_")
    }

    private static func isHTMLNameChar(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c.isNumber || c == "-" || c == "_" || c == ":" || c == ".")
    }

    private static func isCSSIdentStart(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c == "_")
    }

    private static func isCSSIdentChar(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c.isNumber || c == "-" || c == "_")
    }

    private static func isCSSNumberStart(_ chars: [Character], at index: Int) -> Bool {
        let c = chars[index]
        if isASCIIDigit(c) {
            return index == 0 || !isCSSIdentChar(chars[index - 1])
        }
        if c == ".", index + 1 < chars.count, isASCIIDigit(chars[index + 1]) {
            return index == 0 || !isCSSIdentChar(chars[index - 1])
        }
        return false
    }

    private static func previousNonWhitespace(_ chars: [Character], before index: Int) -> Character? {
        var j = index - 1
        while j >= 0 {
            let ch = chars[j]
            if ch != " " && ch != "\t" { return ch }
            j -= 1
        }
        return nil
    }

    private static func isCSSPropertyPosition(_ chars: [Character], before index: Int) -> Bool {
        guard let prev = previousNonWhitespace(chars, before: index) else { return true }
        return prev == "{" || prev == ";" || prev == "("
    }
}
