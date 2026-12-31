// Code block tokenizer: every line must terminate, whatever Unicode it holds,
// and HTML / SVG / CSS / embedded style & script blocks classify accurately.

import XCTest
@testable import Cypher

final class HighlightTests: XCTestCase {
    private func tokenTexts(in line: String, spans: [TokenSpan], cls: TokenClass) -> [String] {
        let chars = Array(line)
        return spans.filter { $0.cls == cls }.map { String(chars[$0.range]) }
    }

    func testNonASCIINumericCharactersTerminate() {
        // `Character.isNumber` is true for these but `isHexDigit` is false; the
        // number scanner used to spin on them until allocation failed.
        let code = "let 一 = \"x\"\nx² + ½ + ① + ٣ + Ⅻ\n# 第一 步"
        for lang in [HighlightLanguage.rust, .python, .bash, .json, .markdown, .html, .css] {
            let lines = Highlighter.highlight(code: code, language: lang)
            XCTAssertEqual(lines.count, 3)
            for spans in lines {
                XCTAssertFalse(spans.contains { $0.range.isEmpty })
            }
        }
    }

    func testASCIINumbersStillHighlight() {
        var carry = LineCarry()
        let spans = Highlighter.tokenizeLine(Array("x = 0x1f + 42"), language: .rust, carry: &carry)
        XCTAssertEqual(spans.filter { $0.cls == .number }.map(\.range), [4..<8, 11..<13])
    }

    func testLanguageTagMappingCoversHtmlSvgXmlAndCss() {
        for tag in ["html", "HTML", "htm", "xhtml", "svg", "xml"] {
            XCTAssertEqual(HighlightLanguage.forTag(tag), .html, "tag \(tag)")
        }
        for tag in ["css", "CSS", "scss"] {
            XCTAssertEqual(HighlightLanguage.forTag(tag), .css, "tag \(tag)")
        }
    }

    func testHtmlTagsAttributesStringsAndMultilineComments() {
        let code = """
            <!doctype html>
            <!-- first comment line
                 second comment line -->
            <svg xmlns="http://www.w3.org/2000/svg"
                 viewBox='0 0 420 220'>
              <rect x="20" width="380" rx="6" />
            </svg>
            """
        let lines = code.components(separatedBy: "\n")
        let spans = Highlighter.highlight(code: code, language: .html)
        XCTAssertEqual(spans.count, lines.count)

        XCTAssertEqual(tokenTexts(in: lines[0], spans: spans[0], cls: .keyword), ["!doctype"])
        XCTAssertEqual(tokenTexts(in: lines[0], spans: spans[0], cls: .attribute), ["html"])

        // Multi-line HTML comment spans across lines 1 and 2.
        XCTAssertEqual(tokenTexts(in: lines[1], spans: spans[1], cls: .comment), ["<!-- first comment line"])
        XCTAssertEqual(tokenTexts(in: lines[2], spans: spans[2], cls: .comment), ["     second comment line -->"])

        // Multi-line opening tag carries attribute state onto line 4.
        XCTAssertEqual(tokenTexts(in: lines[3], spans: spans[3], cls: .keyword), ["svg"])
        XCTAssertEqual(tokenTexts(in: lines[3], spans: spans[3], cls: .attribute), ["xmlns"])
        XCTAssertEqual(
            tokenTexts(in: lines[3], spans: spans[3], cls: .stringLit), ["\"http://www.w3.org/2000/svg\""])
        XCTAssertEqual(tokenTexts(in: lines[4], spans: spans[4], cls: .attribute), ["viewBox"])
        XCTAssertEqual(tokenTexts(in: lines[4], spans: spans[4], cls: .stringLit), ["'0 0 420 220'"])

        XCTAssertEqual(tokenTexts(in: lines[5], spans: spans[5], cls: .keyword), ["rect"])
        XCTAssertEqual(tokenTexts(in: lines[5], spans: spans[5], cls: .attribute), ["x", "width", "rx"])
        XCTAssertEqual(tokenTexts(in: lines[5], spans: spans[5], cls: .stringLit), ["\"20\"", "\"380\"", "\"6\""])
        XCTAssertEqual(tokenTexts(in: lines[6], spans: spans[6], cls: .keyword), ["svg"])
    }

    func testHtmlInlineStyleAndScriptBlocksHighlightAndExitCleanly() {
        let code = """
            <style>
              /* card
                 theme */
              :root { --bg: #0b0b0c; padding: 14px; }
            </style>
            <script>
              const limit = 42; // binary search
              const label = "found";
            </script>
            <p class="done">ok</p>
            """
        let lines = code.components(separatedBy: "\n")
        let spans = Highlighter.highlight(code: code, language: .html)
        XCTAssertEqual(spans.count, lines.count)

        XCTAssertEqual(tokenTexts(in: lines[0], spans: spans[0], cls: .keyword), ["style"])
        XCTAssertEqual(tokenTexts(in: lines[1], spans: spans[1], cls: .comment), ["/* card"])
        XCTAssertEqual(tokenTexts(in: lines[2], spans: spans[2], cls: .comment), ["     theme */"])
        XCTAssertEqual(tokenTexts(in: lines[3], spans: spans[3], cls: .keyword), [":root"])
        XCTAssertEqual(tokenTexts(in: lines[3], spans: spans[3], cls: .attribute), ["--bg", "padding"])
        XCTAssertEqual(tokenTexts(in: lines[3], spans: spans[3], cls: .number), ["#0b0b0c", "14px"])
        XCTAssertEqual(tokenTexts(in: lines[4], spans: spans[4], cls: .keyword), ["style"])

        XCTAssertEqual(tokenTexts(in: lines[5], spans: spans[5], cls: .keyword), ["script"])
        XCTAssertEqual(tokenTexts(in: lines[6], spans: spans[6], cls: .keyword), ["const"])
        XCTAssertEqual(tokenTexts(in: lines[6], spans: spans[6], cls: .number), ["42"])
        XCTAssertEqual(tokenTexts(in: lines[6], spans: spans[6], cls: .comment), ["// binary search"])
        XCTAssertEqual(tokenTexts(in: lines[7], spans: spans[7], cls: .stringLit), ["\"found\""])
        XCTAssertEqual(tokenTexts(in: lines[8], spans: spans[8], cls: .keyword), ["script"])

        // Back in HTML mode after `</script>`.
        XCTAssertEqual(tokenTexts(in: lines[9], spans: spans[9], cls: .keyword), ["p", "p"])
        XCTAssertEqual(tokenTexts(in: lines[9], spans: spans[9], cls: .attribute), ["class"])
        XCTAssertEqual(tokenTexts(in: lines[9], spans: spans[9], cls: .stringLit), ["\"done\""])
    }

    func testStandaloneCssHighlightsRulesColorsUnitsAndComments() {
        let code = """
            @media (prefers-color-scheme: dark) {
              /* dark surface */
              body { background-color: #121212; opacity: 0.85; font-family: "Geist"; }
            }
            """
        let lines = code.components(separatedBy: "\n")
        let spans = Highlighter.highlight(code: code, language: .css)
        XCTAssertEqual(spans.count, lines.count)

        XCTAssertEqual(tokenTexts(in: lines[0], spans: spans[0], cls: .keyword), ["@media", "dark"])
        XCTAssertEqual(tokenTexts(in: lines[0], spans: spans[0], cls: .attribute), ["prefers-color-scheme"])
        XCTAssertEqual(tokenTexts(in: lines[1], spans: spans[1], cls: .comment), ["/* dark surface */"])
        XCTAssertEqual(
            tokenTexts(in: lines[2], spans: spans[2], cls: .attribute),
            ["background-color", "opacity", "font-family"])
        XCTAssertEqual(tokenTexts(in: lines[2], spans: spans[2], cls: .number), ["#121212", "0.85"])
        XCTAssertEqual(tokenTexts(in: lines[2], spans: spans[2], cls: .stringLit), ["\"Geist\""])
    }
}
