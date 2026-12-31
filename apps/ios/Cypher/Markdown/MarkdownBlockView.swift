// Markdown block rendering — metrics ported from crates/ui/src/markdown/render.rs.
//
// Every constant here mirrors the desktop values so the two apps read the same:
// body 14/22, headings (19/27, 16/24, 15/22, 14/22), code 12.5/18, block gap 12.
// Code blocks use a single selectable native text layout with fixed line
// metrics; syntax highlighting remains a paint-only recolor.

import SwiftUI
import UIKit

enum MD {
    static let textSize: CGFloat = 14
    static let lineHeight: CGFloat = 22
    static let blockGap: CGFloat = 12
    static let codeTextSize: CGFloat = 12.5
    static let codeLineHeight: CGFloat = 18
    static let codePaddingX: CGFloat = 12
    static let codePaddingY: CGFloat = 10
    /// The inline-code and file-reference box's corner radius (desktop
    /// render.rs `CODE_BOX_RADIUS`).
    static let inlineCodeRadius: CGFloat = 5
    /// A mention chip's corner radius, as it was before inline code went
    /// neutral (mention chips keep their look).
    static let mentionRadius: CGFloat = 4.5

    static func headingMetrics(_ level: Int) -> (size: CGFloat, line: CGFloat) {
        switch level {
        case 1: return (19, 27)
        case 2: return (16, 24)
        case 3: return (15, 22)
        default: return (14, 22)
        }
    }
}

// MARK: - Tone

/// How markdown views set their text: the transcript's metrics and inks by
/// default, so every surface that doesn't say otherwise reads as it always
/// did. A surface that holds markdown inside chrome of its own (a topic
/// card) passes its own size and the muted tone through the environment
/// (`markdownTone`); nested blocks pick it up from there.
struct MarkdownTone: Equatable {
    var textSize: CGFloat = MD.textSize
    var lineHeight: CGFloat = MD.lineHeight
    var codeTextSize: CGFloat = MD.codeTextSize
    var blockGap: CGFloat = MD.blockGap
    /// One quiet, neutral tone (desktop `RenderOptions::muted`): all text in
    /// the secondary ink, links and code included; list numbers, bullets
    /// and the quote rail in faint neutral ink; fences as plain code, with
    /// no syntax or diff colour and no diagram.
    var muted = false

    static let transcript = MarkdownTone()

    /// A topic card's opened summary: the card's own text size (`size`, as
    /// Dynamic Type has scaled it), the desktop card's proportions
    /// (12.5/18, code a point under the body, block gap 6) and the muted
    /// tone.
    static func card(size: CGFloat) -> MarkdownTone {
        MarkdownTone(
            textSize: size, lineHeight: (size * 18 / 12.5).rounded(), codeTextSize: size - 1,
            blockGap: 6, muted: true)
    }

    /// A heading's size and line height, scaled from the transcript's by
    /// this tone's body size.
    func heading(_ level: Int) -> (size: CGFloat, line: CGFloat) {
        let m = MD.headingMetrics(level)
        return (m.size * textSize / MD.textSize, m.line * lineHeight / MD.lineHeight)
    }

    /// `text` in this tone's ink: unchanged, or (muted) every glyph in the
    /// secondary ink. Colours only, never the layout.
    func ink(_ text: NSAttributedString) -> NSAttributedString {
        guard muted, text.length > 0 else { return text }
        let result = NSMutableAttributedString(attributedString: text)
        result.addAttribute(
            .foregroundColor, value: UIColor(Theme.textMuted),
            range: NSRange(location: 0, length: result.length))
        return result
    }

    /// A list's numbers and bullets.
    var markerColor: Color { muted ? Theme.textFaint : Theme.accent.opacity(0.85) }
}

extension EnvironmentValues {
    @Entry var markdownTone = MarkdownTone.transcript
}

// MARK: - Coalesced chunks & attributed-string memoization

/// One coalesced unit of a rendered markdown document: consecutive prose blocks
/// (`TranscriptTextStyle.isProse`) merge into a single selectable text run
/// (optionally bounded into chunks for lazy `List` / `LazyVStack` rendering),
/// while code blocks, tables, quotes, rules, artifacts, and media stay standalone.
enum MarkdownDocumentChunk: Equatable {
    case prose([MDBlock])
    case block(MDBlock)

    /// Merges consecutive `TranscriptTextStyle.isProse` blocks into `.prose`
    /// runs. When `maxProseBlocks` or `maxProseCharacters` is provided, splits
    /// long contiguous prose runs at top-level block boundaries so `List` /
    /// `LazyVStack` virtualize very long documents without creating giant
    /// monolithic text views or dozens of per-paragraph `UITextView`s.
    nonisolated static func coalesce(
        _ blocks: [TopBlock],
        maxProseBlocks: Int? = nil,
        maxProseCharacters: Int? = nil
    ) -> [MarkdownDocumentChunk] {
        var result: [MarkdownDocumentChunk] = []
        var run: [MDBlock] = []
        var runChars = 0

        func flushRun() {
            guard !run.isEmpty else { return }
            result.append(.prose(run))
            run.removeAll(keepingCapacity: true)
            runChars = 0
        }

        for top in blocks {
            let block = top.block
            if TranscriptTextStyle.isProse(block) {
                let blockChars = estimatedCharacterCount(block)
                let hitsBlockCap = maxProseBlocks.map { run.count >= $0 } ?? false
                let hitsCharCap = maxProseCharacters.map { !run.isEmpty && runChars + blockChars > $0 } ?? false
                if hitsBlockCap || hitsCharCap {
                    flushRun()
                }
                run.append(block)
                runChars += blockChars
            } else {
                flushRun()
                result.append(.block(block))
            }
        }
        flushRun()
        return result
    }

    nonisolated static func estimatedCharacterCount(_ block: MDBlock) -> Int {
        switch block {
        case .paragraph(let runs), .heading(_, let runs):
            return runs.reduce(0) { $0 + $1.text.count }
        case .list(_, let items):
            return items.reduce(0) { total, item in
                total + 4 + item.children.reduce(0) { $0 + estimatedCharacterCount($1) }
            }
        default:
            return 0
        }
    }
}

/// Shared bounded parse + coalesce cache for non-transcript markdown surfaces
/// (`BotMarkdown`, `BotMarkdownListRows`, `MemoryMarkdown`) so panel toggles
/// and re-renders never re-parse unchanged markdown on the main thread.
@MainActor
enum MarkdownDocumentCache {
    private struct ChunkKey: Hashable {
        let text: String
        let maxProseBlocks: Int?
        let maxProseCharacters: Int?
    }

    private static var blockEntries: [String: [TopBlock]] = [:]
    private static var blockOrder: [String] = []
    private static var chunkEntries: [ChunkKey: [MarkdownDocumentChunk]] = [:]
    private static var chunkOrder: [ChunkKey] = []
    private static let capacity = 64

    /// Number of full `MarkdownParser.parse` invocations (exposed for tests).
    private(set) static var parseCount = 0

    static func blocks(_ text: String) -> [TopBlock] {
        if let hit = blockEntries[text] { return hit }
        parseCount += 1
        let parsed = MarkdownParser.parse(text)
        blockEntries[text] = parsed
        blockOrder.append(text)
        if blockOrder.count > capacity {
            blockEntries[blockOrder.removeFirst()] = nil
        }
        return parsed
    }

    static func chunks(
        _ text: String,
        maxProseBlocks: Int? = nil,
        maxProseCharacters: Int? = nil
    ) -> [MarkdownDocumentChunk] {
        let key = ChunkKey(
            text: text,
            maxProseBlocks: maxProseBlocks,
            maxProseCharacters: maxProseCharacters)
        if let hit = chunkEntries[key] { return hit }
        let coalesced = MarkdownDocumentChunk.coalesce(
            blocks(text),
            maxProseBlocks: maxProseBlocks,
            maxProseCharacters: maxProseCharacters)
        chunkEntries[key] = coalesced
        chunkOrder.append(key)
        if chunkOrder.count > capacity {
            chunkEntries[chunkOrder.removeFirst()] = nil
        }
        return coalesced
    }
}

/// Caches one inline markdown paragraph/heading/cell `NSAttributedString`
/// across parent re-renders (matching `ProseTextMemo` / `CodeTextMemo`) so
/// `SelectableTranscriptText` hits pointer equality when content, tone,
/// appearance, and Dynamic Type are unchanged.
@MainActor
final class MarkdownInlineTextMemo {
    struct Key: Equatable {
        let runs: [InlineRun]
        let size: CGFloat
        let weightRaw: CGFloat
        let lineHeight: CGFloat
        let muted: Bool
        let isDark: Bool
        let dynamicTypeSize: DynamicTypeSize
    }

    private var kept: (key: Key, attributed: NSAttributedString)?
    /// Number of `TranscriptTextStyle.inline` builds performed (exposed for tests).
    private(set) var builds = 0

    func resolve(
        runs: [InlineRun],
        size: CGFloat,
        weight: UIFont.Weight = .regular,
        lineHeight: CGFloat,
        tone: MarkdownTone,
        colorScheme: ColorScheme,
        dynamicTypeSize: DynamicTypeSize
    ) -> NSAttributedString {
        let key = Key(
            runs: runs,
            size: size,
            weightRaw: weight.rawValue,
            lineHeight: lineHeight,
            muted: tone.muted,
            isDark: colorScheme == .dark,
            dynamicTypeSize: dynamicTypeSize)
        if let kept, kept.key == key { return kept.attributed }
        builds += 1
        let built = tone.ink(TranscriptTextStyle.inline(runs, size: size, weight: weight, lineHeight: lineHeight))
        let immutable = (built.copy() as? NSAttributedString) ?? NSAttributedString(attributedString: built)
        kept = (key, immutable)
        return immutable
    }
}

/// Caches one coalesced prose chunk's `NSAttributedString` across parent
/// re-renders so right-panel markdown never rebuilds attributed text when
/// blocks, tone, appearance, and Dynamic Type are unchanged.
@MainActor
final class MarkdownProseMemo {
    struct Key: Equatable {
        let blocks: [MDBlock]
        let tone: MarkdownTone
        let blockGap: CGFloat?
        let isDark: Bool
        let dynamicTypeSize: DynamicTypeSize
    }

    private var kept: (key: Key, attributed: NSAttributedString)?
    /// Number of `TranscriptTextStyle.prose` builds performed (exposed for tests).
    private(set) var builds = 0

    func resolve(
        blocks: [MDBlock],
        tone: MarkdownTone,
        blockGap: CGFloat?,
        colorScheme: ColorScheme,
        dynamicTypeSize: DynamicTypeSize
    ) -> NSAttributedString {
        let key = Key(
            blocks: blocks,
            tone: tone,
            blockGap: blockGap,
            isDark: colorScheme == .dark,
            dynamicTypeSize: dynamicTypeSize)
        if let kept, kept.key == key { return kept.attributed }
        builds += 1
        let built = TranscriptTextStyle.prose(blocks, tone: tone, blockGap: blockGap)
        let immutable = (built.copy() as? NSAttributedString) ?? NSAttributedString(attributedString: built)
        kept = (key, immutable)
        return immutable
    }
}

/// Memoized inline markdown text view backed by `MarkdownInlineTextMemo`.
private struct MemoizedInlineMarkdownText: View {
    let runs: [InlineRun]
    let size: CGFloat
    var weight: UIFont.Weight = .regular
    let lineHeight: CGFloat
    var wraps = true
    var hugsContent = false

    @Environment(\.markdownTone) private var tone
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @State private var memo = MarkdownInlineTextMemo()

    var body: some View {
        SelectableTranscriptText(
            attributed: memo.resolve(
                runs: runs,
                size: size,
                weight: weight,
                lineHeight: lineHeight,
                tone: tone,
                colorScheme: colorScheme,
                dynamicTypeSize: dynamicTypeSize),
            wraps: wraps,
            hugsContent: hugsContent
        )
    }
}

/// Renders one `MarkdownDocumentChunk` — either a coalesced prose run in a
/// single memoized `SelectableTranscriptText` or a standalone non-prose block.
struct MarkdownChunkView: View {
    let chunk: MarkdownDocumentChunk
    var cacheKey: String = ""
    var blockGap: CGFloat? = nil

    @Environment(\.markdownTone) private var tone
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @State private var proseMemo = MarkdownProseMemo()

    var body: some View {
        switch chunk {
        case .prose(let blocks):
            SelectableTranscriptText(
                attributed: proseMemo.resolve(
                    blocks: blocks,
                    tone: tone,
                    blockGap: blockGap,
                    colorScheme: colorScheme,
                    dynamicTypeSize: dynamicTypeSize)
            )
            .frame(maxWidth: .infinity, alignment: .leading)
        case .block(let block):
            MarkdownBlockView(block: block, cacheKey: cacheKey)
        }
    }
}

// MARK: - Block view

struct MarkdownBlockView: View {
    let block: MDBlock
    /// Identity for async highlight caching (row id).
    var cacheKey: String = ""
    /// The row is still streaming (an artifact's unclosed fence is still
    /// being written).
    var streaming = false

    @Environment(\.markdownTone) private var tone

    var body: some View {
        switch block {
        case .paragraph(let runs):
            MemoizedInlineMarkdownText(
                runs: runs,
                size: tone.textSize,
                lineHeight: tone.lineHeight
            )
            .frame(maxWidth: .infinity, alignment: .leading)

        case .heading(let level, let runs):
            let m = tone.heading(level)
            MemoizedInlineMarkdownText(
                runs: runs,
                size: m.size,
                weight: .semibold,
                lineHeight: m.line
            )
            .frame(maxWidth: .infinity, alignment: .leading)

        case .codeBlock(let language, let code, _) where tone.muted:
            // Muted: a diagram or a diff is its source, in one ink.
            CodeBlockView(language: language, code: code, cacheKey: cacheKey)

        case .codeBlock(let language, let code, let closed):
            if closed, isMermaidFence(language) {
                MermaidBlockView(code: code)
            } else if DiffFence.isDiff(language) {
                DiffFenceView(code: code)
            } else {
                CodeBlockView(language: language, code: code, cacheKey: cacheKey)
            }

        case .artifact(let kind, let title, let code, let closed, let patch):
            ArtifactCard(kind: kind, title: title, code: code, closed: closed, patch: patch, streaming: streaming)

        case .blockquote(let children):
            BlockquoteView(children: children, cacheKey: cacheKey)

        case .list(let orderedStart, let items):
            ListBlockView(orderedStart: orderedStart, items: items, cacheKey: cacheKey)

        case .table(let header, let rows, let align):
            TableBlockView(header: header, rows: rows, align: align)

        case .rule:
            Rectangle()
                .fill(Theme.border)
                .frame(height: 1)

        case .image(let src, let alt, let caption):
            InlineImageBlock(src: src, alt: alt, caption: caption)

        case .filePreview(let src, let kind):
            FilePreviewBlock(src: src, kind: kind)
        }
    }
}

// MARK: - Code block

struct CodeBlockView: View {
    let language: String?
    let code: String
    var cacheKey: String = ""

    /// An HTML or SVG fence's page, opened from its Preview button.
    @State private var page: ArtifactPage?
    @Environment(\.markdownTone) private var tone
    @Environment(\.openArtifact) private var openArtifact

    var body: some View {
        Group {
            if let language, !language.isEmpty {
                FencePanel {
                    HStack(spacing: 8) {
                        Text(language)
                        Spacer(minLength: 0)
                        if let kind = ArtifactKind(language: language) {
                            Button {
                                let target = ArtifactPage(
                                    kind: kind,
                                    title: ArtifactFence.displayTitle(kind: kind, title: nil, code: code),
                                    code: code)
                                if let openArtifact {
                                    openArtifact(target)
                                } else {
                                    page = target
                                }
                            } label: {
                                Text("Preview").font(Theme.sans(11, weight: .medium))
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("code-block-preview")
                        }
                    }
                } content: {
                    HighlightedCodeView(language: language, code: code, size: tone.codeTextSize)
                }
            } else {
                FencePanel(header: nil) {
                    HighlightedCodeView(language: language, code: code, size: tone.codeTextSize)
                }
            }
        }
        .fullScreenCover(item: $page) { ArtifactViewer(page: $0) }
    }
}

/// A fence's chrome: the rounded panel and, when given, the label strip above
/// its body (desktop `fence_frame`).
struct FencePanel<Header: View, Content: View>: View {
    let header: Header?
    @ViewBuilder let content: Content

    init(@ViewBuilder header: () -> Header, @ViewBuilder content: () -> Content) {
        self.header = header()
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let header {
                header
                    .font(Theme.sans(11))
                    .foregroundStyle(Theme.textMuted)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(whiteAlpha(0.02))
                    .overlay(alignment: .bottom) {
                        Rectangle().fill(Theme.border).frame(height: 1)
                    }
            }
            content
        }
        .background(whiteAlpha(0.035))
        .clipShape(RoundedRectangle(cornerRadius: Theme.panelRadius))
        .overlay(
            RoundedRectangle(cornerRadius: Theme.panelRadius)
                .strokeBorder(whiteAlpha(0.06), lineWidth: 1)
        )
    }
}

extension FencePanel where Header == EmptyView {
    init(header: Header?, @ViewBuilder content: () -> Content) {
        self.header = header
        self.content = content()
    }
}

/// Caches a code block's attributed string across parent re-renders so
/// `SelectableTranscriptText` hits pointer equality when unchanged and applies
/// async syntax-highlight spans via its paint-only path when they land.
@MainActor
final class CodeTextMemo {
    struct Key: Equatable {
        var code: String
        var spans: [[TokenSpan]]
        var size: CGFloat
        var muted: Bool
    }

    private var kept: (key: Key, attributed: NSAttributedString)?
    private(set) var builds = 0

    func resolve(code: String, spans: [[TokenSpan]], size: CGFloat, tone: MarkdownTone) -> NSAttributedString {
        let key = Key(code: code, spans: spans, size: size, muted: tone.muted)
        if let kept, kept.key == key { return kept.attributed }
        builds += 1
        let built = tone.ink(TranscriptTextStyle.code(code, spans: spans, size: size))
        let immutable = (built.copy() as? NSAttributedString) ?? NSAttributedString(attributedString: built)
        kept = (key, immutable)
        return immutable
    }
}

/// A code block's body without its frame: selectable, scrolling sideways
/// rather than wrapping, highlighted off the main thread. Also the body of a
/// tool chip that shows code (a Script's).
struct HighlightedCodeView: View {
    let language: String?
    let code: String
    var size: CGFloat = MD.codeTextSize

    @State private var spans: [[TokenSpan]] = []
    @State private var memo = CodeTextMemo()
    @Environment(\.markdownTone) private var tone

    private struct HighlightKey: Equatable {
        var code: String
        var language: String?
        var muted: Bool
    }

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            SelectableTranscriptText(
                attributed: memo.resolve(code: code, spans: spans, size: size, tone: tone),
                wraps: false
            )
            .padding(.horizontal, MD.codePaddingX)
            .padding(.vertical, MD.codePaddingY)
        }
        .task(id: HighlightKey(code: code, language: language, muted: tone.muted)) {
            // Muted code reads in one ink: nothing to highlight.
            guard !tone.muted, let lang = HighlightLanguage.forTag(language) else {
                if !spans.isEmpty { spans = [] }
                return
            }
            let source = code
            let result = await Task.detached(priority: .utility) {
                Highlighter.highlight(code: source, language: lang)
            }.value
            guard !Task.isCancelled else { return }
            if spans != result { spans = result }
        }
    }

}

// MARK: - Blockquote

struct BlockquoteView: View {
    let children: [MDBlock]
    var cacheKey: String = ""

    @Environment(\.markdownTone) private var tone

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(children.enumerated()), id: \.offset) { ix, child in
                MarkdownBlockView(block: child, cacheKey: "\(cacheKey)/q\(ix)")
                    .foregroundStyle(Theme.textMuted)
            }
        }
        .padding(.leading, 12)
        .padding(.trailing, 10)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            UnevenRoundedRectangle(
                topLeadingRadius: 0, bottomLeadingRadius: 0,
                bottomTrailingRadius: 6, topTrailingRadius: 6
            )
            .fill(tone.muted ? Color.clear : Theme.accent.opacity(0.05))
        )
        .overlay(alignment: .leading) {
            // Muted: a neutral rail.
            Rectangle().fill(tone.muted ? Theme.border : Theme.accent.opacity(0.6)).frame(width: 2)
        }
    }
}

// MARK: - Lists

struct ListBlockView: View {
    let orderedStart: Int?
    let items: [MDListItem]
    var cacheKey: String = ""

    @Environment(\.markdownTone) private var tone

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(Array(items.enumerated()), id: \.offset) { ix, item in
                HStack(alignment: .top, spacing: 8) {
                    marker(ix: ix, item: item)
                        .frame(minWidth: 18, alignment: .trailing)
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(item.children.enumerated()), id: \.offset) { cix, child in
                            MarkdownBlockView(block: child, cacheKey: "\(cacheKey)/l\(ix).\(cix)")
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func marker(ix: Int, item: MDListItem) -> some View {
        if let checked = item.checked {
            Image(systemName: checked ? "checkmark.square.fill" : "square")
                .font(.system(size: 12))
                .foregroundStyle(checked ? tone.markerColor : Theme.textMuted)
                .frame(height: tone.lineHeight)
        } else if let start = orderedStart {
            Text("\(start + ix).")
                .font(Theme.sans(tone.textSize))
                .foregroundStyle(tone.markerColor)
                .frame(height: tone.lineHeight)
        } else {
            Circle()
                .fill(tone.markerColor)
                .frame(width: 5, height: 5)
                .frame(height: tone.lineHeight)
        }
    }
}

// MARK: - Table

struct TableBlockView: View {
    let header: [[InlineRun]]
    let rows: [[[InlineRun]]]
    let align: [MDAlign]

    @Environment(\.markdownTone) private var tone

    var body: some View {
        // Frameless: hairline rules only, no header fill, no outer radius
        // (desktop render.rs tables). Grid keeps columns content-proportional.
        ScrollView(.horizontal, showsIndicators: false) {
            Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
                GridRow {
                    ForEach(Array(header.enumerated()), id: \.offset) { ix, cell in
                        cellView(cell, weight: .bold, column: ix)
                    }
                }
                divider
                ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { ix, cell in
                            cellView(cell, weight: .regular, column: ix)
                        }
                    }
                    divider
                }
            }
        }
    }

    private var divider: some View {
        Rectangle().fill(whiteAlpha(0.10)).frame(height: 1)
            .gridCellUnsizedAxes(.horizontal)
    }

    private func cellView(_ runs: [InlineRun], weight: Font.Weight, column: Int) -> some View {
        let alignment: Alignment =
            column < align.count
            ? (align[column] == .center ? .center : align[column] == .right ? .trailing : .leading)
            : .leading
        return MemoizedInlineMarkdownText(
            runs: runs,
            size: tone.textSize,
            weight: weight == .bold ? .bold : .regular,
            lineHeight: tone.lineHeight,
            wraps: false,
            hugsContent: true
        )
        .padding(12)
        .frame(minWidth: 48, maxWidth: .infinity, alignment: alignment)
    }
}
