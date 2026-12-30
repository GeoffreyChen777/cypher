import XCTest
import UIKit
@testable import Cypher

/// Consecutive prose blocks render as one selectable text, so a drag
/// selection can cross paragraphs, headings and list items; code blocks,
/// tables, quotes and rules keep views of their own.
@MainActor
final class ProseSelectionTests: XCTestCase {
    private func rows(_ text: String, status: MessageStatus = .complete) -> [TranscriptRow] {
        buildRows([.fixture(parts: [.text(id: "t", text: text)], status: status)])
    }

    private func kinds(_ rows: [TranscriptRow]) -> [String] {
        rows.map { row in
            switch row.kind {
            case .prose(let blocks, let streaming): return "prose\(blocks.count)\(streaming ? " live" : "")"
            case .markdown(let block, _):
                if case .codeBlock = block { return "code" }
                if case .blockquote = block { return "quote" }
                return "block"
            default: return "other"
            }
        }
    }

    func testProseBlocksShareARowAndCodeQuotesBreakIt() {
        let reply = """
            # Plan

            First paragraph.

            - one
            - two

            ```swift
            let x = 1
            ```

            After the code.

            > A quote.

            Last paragraph.
            """
        let rows = rows(reply)
        XCTAssertEqual(kinds(rows), ["prose3", "code", "prose1", "quote", "prose1"])
        // Named by their first block, so a run keeps its id as blocks join it.
        XCTAssertEqual(rows.map(\.id), ["m#t.0", "m#t.3", "m#t.4", "m#t.5", "m#t.6"])
        XCTAssertNotNil(rows.last?.timestamp, "the settled reply's time rides its last row")
    }

    func testTheStreamingTailKeepsItsOwnRowUntilTheReplySettles() {
        let text = "One.\n\nTwo.\n\nThree is still arriving"
        XCTAssertEqual(kinds(rows(text, status: .streaming)), ["prose2", "prose1 live"])
        XCTAssertEqual(kinds(rows(text)), ["prose3"])
        XCTAssertEqual(rows(text).first?.id, rows(text, status: .streaming).first?.id)
    }

    func testListsWithCodeKeepTheirOwnView() {
        let list = MDBlock.list(
            orderedStart: nil,
            items: [
                MDListItem(checked: nil, children: [.paragraph([InlineRun(text: "a", style: .plain)])]),
                MDListItem(checked: nil, children: [.codeBlock(language: nil, code: "x")]),
            ])
        XCTAssertFalse(TranscriptTextStyle.isProse(list))
        XCTAssertFalse(TranscriptTextStyle.isProse(.rule))
        XCTAssertFalse(TranscriptTextStyle.isProse(.table(header: [], rows: [], align: [])))
    }

    func testProseReadsAsOneTextWithMarkersAndHangingIndents() throws {
        let blocks = MarkdownParser.parse(
            """
            ## Steps

            Do this:

            1. First
            2. Second
               - nested
            - [x] done
            """
        ).map(\.block)
        let text = TranscriptTextStyle.prose(blocks)
        XCTAssertEqual(text.string, "Steps\nDo this:\n1.\tFirst\n2.\tSecond\n\u{2022}\tnested\n\u{2611}\tdone")

        func style(at needle: String) throws -> NSParagraphStyle {
            let location = (text.string as NSString).range(of: needle).location
            XCTAssertNotEqual(location, NSNotFound, needle)
            return try XCTUnwrap(
                text.attribute(.paragraphStyle, at: location, effectiveRange: nil) as? NSParagraphStyle)
        }
        // The first paragraph sits at the top; the next block keeps the gap.
        XCTAssertEqual(try style(at: "Steps").paragraphSpacingBefore, 0)
        XCTAssertEqual(try style(at: "Steps").minimumLineHeight, MD.headingMetrics(2).line)
        XCTAssertEqual(try style(at: "Do this").paragraphSpacingBefore, MD.blockGap)
        // A list item: marker at the list's edge, wrapped lines on its text.
        let first = try style(at: "1.\tFirst")
        XCTAssertEqual(first.firstLineHeadIndent, 0)
        XCTAssertEqual(first.headIndent, TranscriptTextStyle.listIndent)
        XCTAssertEqual(try style(at: "2.\tSecond").paragraphSpacingBefore, TranscriptTextStyle.listItemGap)
        // Nested one level in.
        let nested = try style(at: "\u{2022}\tnested")
        XCTAssertEqual(nested.firstLineHeadIndent, TranscriptTextStyle.listIndent)
        XCTAssertEqual(nested.headIndent, 2 * TranscriptTextStyle.listIndent)
    }

    func testOneTextViewHoldsTheWholeRun() {
        // Copying across the run gives every paragraph and item, in order.
        let blocks = MarkdownParser.parse("First.\n\nSecond with `code`.\n\n- item").map(\.block)
        let view = UITextView()
        view.attributedText = TranscriptTextStyle.prose(blocks)
        view.selectedRange = NSRange(location: 0, length: view.attributedText.length)
        XCTAssertEqual(
            CommentPrompt.selectedText(view.text, range: view.selectedRange),
            "First.\nSecond with code.\n\u{2022}\titem")
    }

    func testTranscriptRowsCarryTheirEntrysRole() {
        let entries: [MessageEntry] = [
            .fixture("u", role: .user, parts: [.text(id: "t", text: "hi")]),
            .fixture("a", parts: [.text(id: "t", text: "one\n\ntwo")], createdAt: 2),
        ]
        let rows = buildRows(entries, pending: [PendingSend(messageId: "p", text: "later", at: 3)])
        // "one" and "two" are one prose row: a selection crosses them.
        XCTAssertEqual(rows.map(\.role), [.user, .assistant, .user])
    }

    func testMarkdownDocumentChunkCoalescesProseAndBoundsLongDocuments() {
        let doc = """
            # Title

            First paragraph.

            Second paragraph.

            - item a
            - item b

            ```swift
            let x = 1
            ```

            Third paragraph.

            > Quote block.

            Fourth paragraph.
            """
        let parsed = MarkdownParser.parse(doc)
        let unbounded = MarkdownDocumentChunk.coalesce(parsed)
        XCTAssertEqual(unbounded.count, 5)
        if case .prose(let firstRun) = unbounded[0] {
            XCTAssertEqual(firstRun.count, 4, "heading + 2 paragraphs + prose list coalesce into 1 UITextView")
        } else {
            XCTFail("expected leading prose chunk")
        }
        if case .block(.codeBlock) = unbounded[1] {} else { XCTFail("expected standalone code block") }
        if case .prose(let midRun) = unbounded[2] {
            XCTAssertEqual(midRun.count, 1)
        } else {
            XCTFail("expected middle prose chunk")
        }
        if case .block(.blockquote) = unbounded[3] {} else { XCTFail("expected standalone blockquote") }
        if case .prose(let tailRun) = unbounded[4] {
            XCTAssertEqual(tailRun.count, 1)
        } else {
            XCTFail("expected trailing prose chunk")
        }

        // Bounded chunking splits long prose runs at block boundaries for lazy List virtualization.
        let longProse = (1...14).map { "Paragraph \($0) with enough body text to exceed the chunk cap." }
            .joined(separator: "\n\n")
        let bounded = MarkdownDocumentChunk.coalesce(
            MarkdownParser.parse(longProse),
            maxProseBlocks: 5,
            maxProseCharacters: 1_400)
        XCTAssertEqual(bounded.count, 3)
        XCTAssertEqual(
            bounded.map {
                if case .prose(let blocks) = $0 { return blocks.count }
                return 0
            },
            [5, 5, 4])

        // Shared parse cache reuses parsed blocks without re-parsing unchanged text.
        let uniqueDoc = "# Cached\n\nBody \(UUID().uuidString)"
        let before = MarkdownDocumentCache.parseCount
        let firstChunks = MarkdownDocumentCache.chunks(uniqueDoc)
        let secondChunks = MarkdownDocumentCache.chunks(uniqueDoc)
        XCTAssertEqual(MarkdownDocumentCache.parseCount, before + 1)
        XCTAssertEqual(firstChunks, secondChunks)
    }

    func testMarkdownProseAndInlineMemosHitPointerEqualityAndInvalidateOnAppearanceChange() throws {
        let blocks = MarkdownParser.parse("## Heading\n\nParagraph text.").map(\.block)
        let proseMemo = MarkdownProseMemo()

        let a = proseMemo.resolve(
            blocks: blocks,
            tone: .transcript,
            blockGap: 8,
            colorScheme: .light,
            dynamicTypeSize: .large)
        let b = proseMemo.resolve(
            blocks: blocks,
            tone: .transcript,
            blockGap: 8,
            colorScheme: .light,
            dynamicTypeSize: .large)
        XCTAssertTrue(a === b, "unchanged key must return the exact same NSAttributedString instance")
        XCTAssertEqual(proseMemo.builds, 1)

        // Custom blockGap is reflected in paragraph spacing.
        let secondParaLoc = (a.string as NSString).range(of: "Paragraph text.").location
        let paraStyle = try XCTUnwrap(
            a.attribute(.paragraphStyle, at: secondParaLoc, effectiveRange: nil) as? NSParagraphStyle)
        XCTAssertEqual(paraStyle.paragraphSpacingBefore, 8)

        // Switching colorScheme, dynamicTypeSize, or MarkdownTone rebuilds cleanly.
        let dark = proseMemo.resolve(
            blocks: blocks,
            tone: .transcript,
            blockGap: 8,
            colorScheme: .dark,
            dynamicTypeSize: .large)
        XCTAssertFalse(a === dark)
        XCTAssertEqual(proseMemo.builds, 2)

        let cardTone = proseMemo.resolve(
            blocks: blocks,
            tone: .card(size: 12.5),
            blockGap: nil,
            colorScheme: .dark,
            dynamicTypeSize: .large)
        XCTAssertFalse(dark === cardTone)
        XCTAssertEqual(proseMemo.builds, 3)

        let inlineMemo = MarkdownInlineTextMemo()
        let runs = [InlineRun(text: "Hello world", style: .plain)]
        let i1 = inlineMemo.resolve(
            runs: runs,
            size: MD.textSize,
            lineHeight: MD.lineHeight,
            tone: .transcript,
            colorScheme: .light,
            dynamicTypeSize: .large)
        let i2 = inlineMemo.resolve(
            runs: runs,
            size: MD.textSize,
            lineHeight: MD.lineHeight,
            tone: .transcript,
            colorScheme: .light,
            dynamicTypeSize: .large)
        XCTAssertTrue(i1 === i2)
        XCTAssertEqual(inlineMemo.builds, 1)

        let i3 = inlineMemo.resolve(
            runs: runs,
            size: MD.textSize,
            lineHeight: MD.lineHeight,
            tone: .transcript,
            colorScheme: .light,
            dynamicTypeSize: .accessibility1)
        XCTAssertFalse(i1 === i3)
        XCTAssertEqual(inlineMemo.builds, 2)
    }
}
