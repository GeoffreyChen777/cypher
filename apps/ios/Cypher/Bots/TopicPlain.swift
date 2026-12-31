// Markdown as card text: the Swift twin of bot_topics.rs' flattener
// (`topic_plain_text`, `topic_plain_paragraph`) and the resting card's count
// line (`topic_text_is_chinese`, `topic_card_count_line`), pinned to it by
// workspace-topics-v1.json's `plainText`, `cardLanguage`, `countLine` and
// `restingCard` sections.
//
// A summary, a decision and the owner's words are markdown, and a card draws
// them as plain text: the markers go, the words stay. It is a tiny tokenizer,
// not a renderer, ported line for line and run over Unicode scalars (as the
// engine's `char` loop is), so both clients cut and join at the same
// characters. Per line, outside a fence: fence lines are dropped and the lines
// inside kept as written; blank lines, thematic breaks, setext underlines and
// table alignment rows are dropped; leading `>`, `#`…`######` (and closing
// `#`s), `-`/`*`/`+`, `1.`/`1)` and a task box after a bullet are dropped,
// repeatedly; a table row's cells are joined with " · ". Inline: escapes keep
// their character, code spans their text, links/images/autolinks their text,
// and emphasis/strikethrough runs lose their marks only where an opening run
// meets a closing run of the same length — never between two word-or-path
// characters (`data/rank_*.pt`, `snake_case`), nor an `_` run with a letter
// or digit on its outer side. Where a span's marks went (code span, link or
// image text, autolink, a pair of emphasis/strikethrough runs) the spaces
// around it go too where they would stand between two characters Chinese or
// Japanese sets with no space, or beside CJK/full-width punctuation
// (`tighten`): "讨论了 `磁盘空间` 和 `target/`" reads "讨论了磁盘空间和 target/";
// a Latin word keeps its spaces.

import Foundation

enum TopicPlain {
    typealias Scalars = [Unicode.Scalar]

    static func isSpace(_ c: Unicode.Scalar) -> Bool { c.properties.isWhitespace }

    /// Rust's `char::is_alphanumeric`: Alphabetic, or a number (Nd, Nl, No).
    static func isAlphanumeric(_ c: Unicode.Scalar) -> Bool {
        if c.properties.isAlphabetic { return true }
        switch c.properties.generalCategory {
        case .decimalNumber, .letterNumber, .otherNumber: return true
        default: return false
        }
    }

    static func isASCIIAlphanumeric(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0x30...0x39, 0x41...0x5A, 0x61...0x7A: return true
        default: return false
        }
    }

    static func isASCIIDigit(_ c: Unicode.Scalar) -> Bool { (0x30...0x39).contains(c.value) }

    static func isASCIIAlphabetic(_ c: Unicode.Scalar) -> Bool {
        (0x41...0x5A).contains(c.value) || (0x61...0x7A).contains(c.value)
    }

    static func isASCIIPunctuation(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0x21...0x2F, 0x3A...0x40, 0x5B...0x60, 0x7B...0x7E: return true
        default: return false
        }
    }

    /// `is_word_or_path`: a mark between two of these is part of a name.
    static func isWordOrPath(_ c: Unicode.Scalar) -> Bool {
        isASCIIAlphanumeric(c) || c == "/" || c == "." || c == "_" || c == "-"
    }

    /// `is_wide_punct`: CJK and full-width punctuation, after which two
    /// joined lines take no space.
    static func isWidePunct(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0x3000...0x303F, 0xFE30...0xFE4F, 0xFF01...0xFF0F, 0xFF1A...0xFF20, 0xFF3B...0xFF40,
            0xFF5B...0xFF65:
            return true
        default:
            return false
        }
    }

    /// `sets_tight`: an ideograph, kana, bopomofo, CJK punctuation, a full- or
    /// half-width form — set with no space beside another one. Not hangul.
    static func setsTight(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0x2E80...0x2FFF, 0x3001...0x303F, 0x3040...0x30FF, 0x3100...0x31FF, 0x3400...0x4DBF,
            0x4E00...0x9FFF, 0xF900...0xFAFF, 0xFE30...0xFE4F, 0xFF01...0xFF9F, 0x20000...0x2FA1F:
            return true
        default:
            return false
        }
    }

    /// `meets_tight`: two `setsTight` characters, or either one CJK or
    /// full-width punctuation.
    static func meetsTight(_ a: Unicode.Scalar, _ b: Unicode.Scalar) -> Bool {
        (setsTight(a) && setsTight(b)) || isWidePunct(a) || isWidePunct(b)
    }

    static func trimStart(_ s: ArraySlice<Unicode.Scalar>) -> ArraySlice<Unicode.Scalar> {
        s.drop { isSpace($0) }
    }

    static func trimEnd(_ s: ArraySlice<Unicode.Scalar>) -> ArraySlice<Unicode.Scalar> {
        var s = s
        while let last = s.last, isSpace(last) { s.removeLast() }
        return s
    }

    static func string<S: Sequence>(_ s: S) -> String where S.Element == Unicode.Scalar {
        var view = String.UnicodeScalarView()
        view.append(contentsOf: s)
        return String(view)
    }

    // MARK: Lines

    /// `fence_of`: three or more backticks or tildes.
    static func fence(_ line: ArraySlice<Unicode.Scalar>) -> (mark: Unicode.Scalar, count: Int)? {
        guard let first = line.first, first == "`" || first == "~" else { return nil }
        let n = line.prefix { $0 == first }.count
        return n >= 3 ? (first, n) : nil
    }

    static func isThematicBreak(_ line: ArraySlice<Unicode.Scalar>) -> Bool {
        let marks = line.filter { !isSpace($0) }
        guard marks.count >= 3, let first = marks.first, first == "-" || first == "*" || first == "_" else {
            return false
        }
        return marks.allSatisfy { $0 == first }
    }

    static func isTableRule(_ line: ArraySlice<Unicode.Scalar>) -> Bool {
        line.contains("|") && line.contains("-")
            && line.allSatisfy { $0 == "|" || $0 == "-" || $0 == ":" || isSpace($0) }
    }

    /// Whether `s` is empty or starts with whitespace.
    static func breaks(_ s: ArraySlice<Unicode.Scalar>) -> Bool { s.first.map(isSpace) ?? true }

    private static let taskBoxes: [[Unicode.Scalar]] = [
        Array("[ ]".unicodeScalars),
        Array("[x]".unicodeScalars),
        Array("[X]".unicodeScalars),
    ]

    private static let autolinkPrefixes: [[Unicode.Scalar]] = [
        Array("http://".unicodeScalars),
        Array("https://".unicodeScalars),
        Array("mailto:".unicodeScalars),
    ]

    /// `strip_block_markers`: the line without its leading block markers,
    /// and whether one of them was a heading.
    static func stripBlockMarkers(_ line: ArraySlice<Unicode.Scalar>) -> (ArraySlice<Unicode.Scalar>, Bool) {
        var rest = trimStart(line)
        var heading = false
        var bullet = false
        while true {
            let beforeStart = rest.startIndex
            let beforeEnd = rest.endIndex
            if rest.first == ">" { rest = trimStart(rest.dropFirst()) }
            var hashes = 0
            for c in rest {
                if c == "#" { hashes += 1 } else { break }
            }
            if (1...6).contains(hashes) {
                let after = rest.dropFirst(hashes)
                if breaks(after) {
                    heading = true
                    rest = trimStart(after)
                    let body = trimEnd(rest)
                    var closing = body
                    while closing.last == "#" { closing.removeLast() }
                    if closing.count < body.count, closing.isEmpty || isSpace(closing.last!) {
                        rest = closing
                    }
                }
            }
            if let first = rest.first, first == "-" || first == "*" || first == "+" {
                let after = rest.dropFirst()
                if breaks(after) {
                    rest = trimStart(after)
                    bullet = true
                }
            }
            var digits = 0
            for c in rest {
                if isASCIIDigit(c) { digits += 1 } else { break }
            }
            if (1...9).contains(digits) {
                let after = rest.dropFirst(digits)
                if let mark = after.first, mark == "." || mark == ")", breaks(after.dropFirst()) {
                    rest = trimStart(after.dropFirst())
                }
            }
            if bullet {
                for box in taskBoxes {
                    if rest.starts(with: box), breaks(rest.dropFirst(box.count)) {
                        rest = trimStart(rest.dropFirst(box.count))
                    }
                }
            }
            if rest.startIndex == beforeStart && rest.endIndex == beforeEnd {
                return (rest, heading)
            }
        }
    }

    // MARK: Inline

    /// `Tok`: `opens`/`closes` mark the first/last character of what a
    /// removed mark held, which `tighten` reads.
    struct Tok {
        var c: Unicode.Scalar
        var lit: Bool
        var opens = false
        var closes = false
    }

    /// `mark_span`: the first token opens the span, the last closes it.
    static func markSpan(_ toks: inout [Tok], _ range: Range<Int>) {
        guard !range.isEmpty else { return }
        toks[range.lowerBound].opens = true
        toks[range.upperBound - 1].closes = true
    }

    static func spanned(_ toks: [Tok]) -> [Tok] {
        var toks = toks
        markSpan(&toks, 0..<toks.count)
        return toks
    }

    /// `matching`: the index just past the `close` matching the `open` at `at`.
    static func matching(_ chars: Scalars, _ at: Int, _ open: Unicode.Scalar, _ close: Unicode.Scalar) -> Int? {
        var depth = 0
        var n = at
        while n < chars.count {
            let c = chars[n]
            if c == "\\" {
                n += 1
            } else if c == open {
                depth += 1
            } else if c == close {
                depth -= 1
                if depth == 0 { return n + 1 }
            }
            n += 1
        }
        return nil
    }

    private static func emphasisBit(_ mark: Unicode.Scalar) -> UInt8 {
        switch mark {
        case "*": 1
        case "_": 2
        case "~": 4
        default: 0
        }
    }

    /// `inline_tokens`: code spans, escapes, links and autolinks resolved.
    static func inlineTokens(_ chars: Scalars) -> [Tok] {
        inlineTokensWithHints(chars).toks
    }

    private static func inlineTokensWithHints(_ chars: Scalars) -> (toks: [Tok], emphasisMask: UInt8, hasSpan: Bool) {
        var out: [Tok] = []
        out.reserveCapacity(chars.count)
        var emphasisMask: UInt8 = 0
        var hasSpan = false
        var n = 0
        let count = chars.count
        while n < count {
            let c = chars[n]
            if c == "\\", n + 1 < count, isASCIIPunctuation(chars[n + 1]) {
                out.append(Tok(c: chars[n + 1], lit: true))
                n += 2
                continue
            }
            if c == "`" {
                var run = 1
                while n + run < count && chars[n + run] == "`" { run += 1 }
                var m = n + run
                var close: Int?
                while m < count {
                    if chars[m] == "`" {
                        var other = 1
                        while m + other < count && chars[m + other] == "`" { other += 1 }
                        if other == run {
                            close = m
                            break
                        }
                        m += other
                    } else {
                        m += 1
                    }
                }
                if let end = close {
                    var body = chars[(n + run)..<end]
                    if body.count >= 2, body.first == " ", body.last == " ", body.contains(where: { $0 != " " }) {
                        body = body.dropFirst().dropLast()
                    }
                    let startOut = out.count
                    for scalar in body {
                        out.append(Tok(c: scalar, lit: true))
                    }
                    if out.count > startOut {
                        markSpan(&out, startOut..<out.count)
                        hasSpan = true
                    }
                    n = end + run
                } else {
                    for idx in n..<(n + run) {
                        out.append(Tok(c: chars[idx], lit: true))
                    }
                    n += run
                }
                continue
            }
            let image = c == "!" && n + 1 < count && chars[n + 1] == "["
            if c == "[" || image {
                let open = image ? n + 1 : n
                if let after = matching(chars, open, "[", "]") {
                    var target: Int?
                    if after < count {
                        if chars[after] == "(" {
                            target = matching(chars, after, "(", ")")
                        } else if chars[after] == "[" {
                            target = matching(chars, after, "[", "]")
                        }
                    }
                    if let end = target {
                        let text = Array(chars[(open + 1)..<(after - 1)])
                        let inner = inlineTokensWithHints(text)
                        emphasisMask |= inner.emphasisMask
                        let startOut = out.count
                        out.append(contentsOf: inner.toks)
                        if out.count > startOut {
                            markSpan(&out, startOut..<out.count)
                            hasSpan = true
                        }
                        n = end
                        continue
                    }
                }
            }
            if c == "<" {
                let rest = chars[(n + 1)...]
                if let close = rest.firstIndex(of: ">") {
                    let inner = rest[rest.startIndex..<close]
                    let isURL = autolinkPrefixes.contains { inner.starts(with: $0) }
                    if isURL, !inner.contains(where: isSpace) {
                        let startOut = out.count
                        for scalar in inner {
                            out.append(Tok(c: scalar, lit: true))
                        }
                        if out.count > startOut {
                            markSpan(&out, startOut..<out.count)
                            hasSpan = true
                        }
                        n = close + 1
                        continue
                    }
                }
            }
            emphasisMask |= emphasisBit(c)
            out.append(Tok(c: c, lit: false))
            n += 1
        }
        return (out, emphasisMask, hasSpan)
    }

    /// `EMPHASIS_RUNS`: the longest runs first.
    static let emphasisRuns: [(Unicode.Scalar, Int)] = [
        ("*", 3), ("_", 3), ("*", 2), ("_", 2), ("~", 2), ("*", 1), ("_", 1),
    ]

    /// `strip_emphasis`: the marks that pair up, removed.
    static func stripEmphasis(_ input: [Tok]) -> [Tok] {
        stripEmphasisWithHints(input, emphasisMask: 0x7).toks
    }

    private static func stripEmphasisWithHints(_ input: [Tok], emphasisMask: UInt8) -> (toks: [Tok], stripped: Bool) {
        guard emphasisMask != 0 else { return (input, false) }
        var toks = input
        var stripped = false
        func runAt(_ at: Int, _ mark: Unicode.Scalar) -> Int {
            if at > 0, !toks[at - 1].lit, toks[at - 1].c == mark { return 0 }
            var len = 0
            let count = toks.count
            while at + len < count && !toks[at + len].lit && toks[at + len].c == mark {
                len += 1
            }
            return len
        }
        for (mark, len) in emphasisRuns {
            guard (emphasisMask & emphasisBit(mark)) != 0 else { continue }
            func side(_ at: Int, _ end: Int) -> (Unicode.Scalar?, Unicode.Scalar?, Bool) {
                let prev = at > 0 ? toks[at - 1].c : nil
                let next = end < toks.count ? toks[end].c : nil
                let inside = (prev.map(isWordOrPath) ?? false) && (next.map(isWordOrPath) ?? false)
                return (prev, next, inside)
            }
            func opens(_ at: Int) -> Bool {
                let (prev, next, inside) = side(at, at + len)
                return (next.map { !isSpace($0) } ?? false) && !inside
                    && !(mark == "_" && (prev.map(isAlphanumeric) ?? false))
            }
            func closes(_ at: Int) -> Bool {
                let (prev, next, inside) = side(at, at + len)
                return (prev.map { !isSpace($0) } ?? false) && !inside
                    && !(mark == "_" && (next.map(isAlphanumeric) ?? false))
            }
            var n = 0
            while n < toks.count {
                if runAt(n, mark) != len || !opens(n) {
                    n += 1
                    continue
                }
                var close: Int?
                var m = n + len + 1
                while m < toks.count {
                    let run = runAt(m, mark)
                    if run == len, closes(m) {
                        close = m
                        break
                    }
                    m += max(run, 1)
                }
                if let m = close {
                    toks.removeSubrange(m..<(m + len))
                    toks.removeSubrange(n..<(n + len))
                    markSpan(&toks, n..<(m - len))
                    stripped = true
                    n = m - len
                } else {
                    n += len
                }
            }
        }
        return (toks, stripped)
    }

    /// `tighten`: a run of unescaped whitespace with a span starting right
    /// after it or ending right before it goes when the two characters it
    /// stands between `meetsTight`.
    static func tighten(_ toks: [Tok]) -> [Tok] {
        func space(_ t: Tok) -> Bool { !t.lit && isSpace(t.c) }
        var out: [Tok] = []
        out.reserveCapacity(toks.count)
        var n = 0
        let count = toks.count
        while n < count {
            if !space(toks[n]) {
                out.append(toks[n])
                n += 1
                continue
            }
            var end = n + 1
            while end < count && space(toks[end]) { end += 1 }
            var stray = false
            if n > 0, end < count {
                let (before, after) = (toks[n - 1], toks[end])
                stray = (before.closes || after.opens) && meetsTight(before.c, after.c)
            }
            if !stray { out.append(contentsOf: toks[n..<end]) }
            n = end
        }
        return out
    }

    /// `plain_inline`: one line's inline marks resolved, trimmed.
    static func plainInline(_ line: ArraySlice<Unicode.Scalar>) -> Scalars {
        let inline = inlineTokensWithHints(Array(line))
        let emphasized = stripEmphasisWithHints(inline.toks, emphasisMask: inline.emphasisMask)
        let toks = (inline.hasSpan || emphasized.stripped) ? tighten(emphasized.toks) : emphasized.toks
        var start = 0
        var end = toks.count
        while start < end && isSpace(toks[start].c) { start += 1 }
        while end > start && isSpace(toks[end - 1].c) { end -= 1 }
        guard start < end else { return [] }
        var out: Scalars = []
        out.reserveCapacity(end - start)
        for idx in start..<end {
            out.append(toks[idx].c)
        }
        return out
    }

    struct Line {
        var text: Scalars
        var heading: Bool
    }

    private static func collapsedColumns(_ scalars: Scalars) -> Int {
        var cols = 0
        var lastSpace = false
        for c in scalars {
            if isSpace(c) {
                if !lastSpace {
                    cols += 1
                    lastSpace = true
                }
            } else {
                cols += TopicAbstract.columns(c)
                lastSpace = false
            }
        }
        return cols
    }

    /// `plain_lines`: a summary's lines as card text, blank ones left out.
    /// When `stopAfterColumns` is provided, stops parsing once enough non-empty
    /// lines have accumulated to exceed that column budget (plus safety margin
    /// so any preceding heading's trailing colon is always known accurately).
    static func lines(_ markdown: String, stopAfterColumns: Int? = nil) -> (lines: [Line], truncated: Bool) {
        var out: [Line] = []
        var fenced: (mark: Unicode.Scalar, count: Int)?
        var accumulatedCols = 0
        let stopBudget = stopAfterColumns.map { $0 + 24 }
        var raws = Array(markdown.unicodeScalars).split(separator: "\n", omittingEmptySubsequences: false)
        // Rust's `str::lines` yields no last line after a final '\n'.
        if let last = raws.last, last.isEmpty { raws.removeLast() }
        for (idx, rawItem) in raws.enumerated() {
            var raw = rawItem
            if raw.last == "\r" { raw.removeLast() }
            let line = trimEnd(raw)
            let trimmed = trimStart(line)
            if let open = fenced {
                let closes =
                    fence(trimmed).map {
                        $0.mark == open.mark && $0.count >= open.count
                            && trimmed.dropFirst($0.count).allSatisfy(isSpace)
                    } ?? false
                if closes {
                    fenced = nil
                } else if !trimmed.isEmpty {
                    let text = Array(line)
                    out.append(Line(text: text, heading: false))
                    if let stopBudget {
                        accumulatedCols += collapsedColumns(text)
                        if accumulatedCols > stopBudget, idx + 1 < raws.count {
                            return (out, true)
                        }
                    }
                }
                continue
            }
            if let open = fence(trimmed) {
                fenced = open
                continue
            }
            let underline = trimmed.allSatisfy { $0 == "=" }
            if trimmed.isEmpty || underline || isThematicBreak(trimmed) || isTableRule(trimmed) { continue }
            let (body, heading) = stripBlockMarkers(trimmed)
            let text: Scalars
            if body.first == "|" {
                var cells = body
                while cells.first == "|" { cells.removeFirst() }
                while cells.last == "|" { cells.removeLast() }
                var joinedCells: Scalars = []
                var firstCell = true
                for rawCell in cells.split(separator: "|", omittingEmptySubsequences: false) {
                    let cell = plainInline(rawCell)
                    guard !cell.isEmpty else { continue }
                    if !firstCell {
                        joinedCells.append(" ")
                        joinedCells.append("\u{00B7}")
                        joinedCells.append(" ")
                    }
                    joinedCells.append(contentsOf: cell)
                    firstCell = false
                }
                text = joinedCells
            } else {
                text = plainInline(body)
            }
            if !text.isEmpty {
                out.append(Line(text: text, heading: heading))
                if let stopBudget {
                    accumulatedCols += collapsedColumns(text)
                    if accumulatedCols > stopBudget, idx + 1 < raws.count {
                        return (out, true)
                    }
                }
            }
        }
        return (out, false)
    }
}

/// Markdown as a card's plain text, one line per line that says something
/// (bot_topics.rs `topic_plain_text`): what an expanded card shows of a
/// summary.
func topicPlainText(_ markdown: String) -> String {
    TopicPlain.lines(markdown).lines.map { TopicPlain.string($0.text) }.joined(separator: "\n")
}

/// Markdown as one paragraph of plain text (bot_topics.rs
/// `topic_plain_paragraph`): the lines joined by single spaces — none after
/// CJK or full-width punctuation or between two CJK characters — a heading
/// without punctuation of its own taking `：` after a CJK character and `:`
/// otherwise. What an abstract is cut from, and how a decision and the
/// owner's words are shown.
func topicPlainParagraph(_ markdown: String) -> String {
    let lines = TopicPlain.lines(markdown).lines
    var joined: [Unicode.Scalar] = []
    joined.reserveCapacity(markdown.unicodeScalars.count)
    for (n, line) in lines.enumerated() {
        let last = joined.last
        let first = line.text.first
        let tight =
            last.map {
                TopicPlain.isWidePunct($0) || (TopicAbstract.isWide($0) && (first.map(TopicAbstract.isWide) ?? false))
            } ?? false
        if n > 0, !tight { joined.append(" ") }
        joined.append(contentsOf: line.text)
        let end = line.text.last
        if line.heading, n + 1 < lines.count, !(end.map { TopicAbstract.trailing.contains($0) } ?? false) {
            joined.append((end.map(TopicAbstract.isWide) ?? false) ? "：" : ":")
        }
    }
    return TopicAbstract.oneParagraphScalars(joined)
}

/// Bounded plain-paragraph prefix for compact 2-line list previews (e.g.
/// History topic rows): uses the exact same Markdown flattener as
/// `topicPlainParagraph`, stops parsing early once `maxColumns` columns have
/// been produced, and caps the returned string so CoreText never shapes
/// 1,000+ char summaries for a 2-line `Text(...).lineLimit(2)` cell.
/// When the full paragraph fits within `maxColumns`, returns the exact same
/// string as `topicPlainParagraph`.
func topicPlainParagraphPreview(_ markdown: String, maxColumns: Int = 320) -> String {
    guard maxColumns > 0 else { return "" }
    let (lines, stoppedEarly) = TopicPlain.lines(markdown, stopAfterColumns: maxColumns)
    guard !lines.isEmpty else { return "" }
    var joined: [Unicode.Scalar] = []
    joined.reserveCapacity(min(markdown.unicodeScalars.count, maxColumns + 64))
    for (n, line) in lines.enumerated() {
        let last = joined.last
        let first = line.text.first
        let tight =
            last.map {
                TopicPlain.isWidePunct($0) || (TopicAbstract.isWide($0) && (first.map(TopicAbstract.isWide) ?? false))
            } ?? false
        if n > 0, !tight { joined.append(" ") }
        joined.append(contentsOf: line.text)
        let end = line.text.last
        if line.heading, n + 1 < lines.count || stoppedEarly,
            !(end.map { TopicAbstract.trailing.contains($0) } ?? false)
        {
            joined.append((end.map(TopicAbstract.isWide) ?? false) ? "：" : ":")
        }
    }
    let paragraph = TopicAbstract.oneParagraphScalars(joined)
    var cols = 0
    var cutIndex: String.Index?
    var idx = paragraph.startIndex
    while idx < paragraph.endIndex {
        let next = paragraph.index(after: idx)
        var charCols = 0
        for scalar in paragraph[idx..<next].unicodeScalars {
            charCols += TopicAbstract.columns(scalar)
        }
        if cols + charCols > maxColumns {
            cutIndex = idx
            break
        }
        cols += charCols
        idx = next
    }
    guard let cutIndex else {
        return stoppedEarly ? paragraph + "…" : paragraph
    }
    var trimmed = paragraph[..<cutIndex]
    while let last = trimmed.last, last.isWhitespace {
        trimmed = trimmed.dropLast()
    }
    return String(trimmed) + "…"
}

/// Whether a card's own text reads as Chinese (bot_topics.rs
/// `topic_text_is_chinese`): a Han character, and no fewer Han characters
/// than Latin words.
func topicTextIsChinese(_ text: String) -> Bool {
    var han = 0
    var words = 0
    var inWord = false
    for c in text.unicodeScalars {
        switch c.value {
        case 0x3400...0x4DBF, 0x4E00...0x9FFF, 0xF900...0xFAFF, 0x20000...0x3FFFD: han += 1
        default: break
        }
        let letter = TopicPlain.isASCIIAlphabetic(c)
        if letter, !inWord { words += 1 }
        inWord = letter
    }
    return han > 0 && han >= words
}

/// A resting card's last, faintest line (bot_topics.rs
/// `topic_card_count_line`): "5 decisions · open to read", "5 项决定 · 展开查看";
/// nil for no decisions.
func topicCardCountLine(_ decisions: Int, chinese: Bool) -> String? {
    guard decisions > 0 else { return nil }
    return chinese ? "\(decisions) 项决定 · 展开查看" : "\(topicDecisionsLabel(decisions)) · open to read"
}
