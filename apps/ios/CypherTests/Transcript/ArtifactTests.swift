import XCTest

@testable import Cypher

/// Artifact fences read the way the desktop reads them (parser.rs
/// `artifact_info` / `fence_closed`, whose tests these mirror), and open as a
/// page.
final class ArtifactTests: XCTestCase {
    private func blocks(_ source: String) -> [MDBlock] {
        MarkdownParser.parse(source).map(\.block)
    }

    private func artifact(_ source: String) -> (ArtifactKind, String?, String, Bool)? {
        guard case .artifact(let kind, let title, let code, let closed, false) = blocks(source).first else {
            return nil
        }
        return (kind, title, code, closed)
    }

    func testArtifactFencesCarryKindTitleAndCode() throws {
        let page = try XCTUnwrap(artifact("```html artifact title=\"Bubble sort\"\n<p>a</p>\n<p>b</p>\n```\n"))
        XCTAssertEqual(page.0, .html)
        XCTAssertEqual(page.1, "Bubble sort")
        XCTAssertEqual(page.2, "<p>a</p>\n<p>b</p>")
        XCTAssertTrue(page.3)
        // The marker can come first; titles may be single-quoted or bare.
        XCTAssertEqual(artifact("```artifact svg title='Logo'\n<svg/>\n```")?.0, .svg)
        XCTAssertEqual(artifact("```Artifact HTML title=Plain\nx\n```")?.1, "Plain")
        // No language: HTML. A blank title is none.
        XCTAssertEqual(artifact("```artifact\nx\n```")?.0, .html)
        XCTAssertNil(try XCTUnwrap(artifact("```html artifact title=\"  \"\nx\n```")).1)
    }

    func testOnlyMarkedRenderableFencesAreArtifacts() {
        for source in [
            "```html\n<p>x</p>\n```",
            "```python artifact\nprint(1)\n```",
            "```html title=\"artifact\"\n<p>x</p>\n```",
            "```html artifacts\n<p>x</p>\n```",
        ] {
            guard case .codeBlock = blocks(source).first else {
                return XCTFail("not a code block: \(source)")
            }
        }
    }

    func testPatchFencesNameThePageTheyEdit() {
        let source =
            "```html artifact-patch title=\"Session explainer\"\n<<<<<<< SEARCH\na\n=======\nb\n>>>>>>> REPLACE\n```\n"
        XCTAssertEqual(
            blocks(source).first,
            .artifact(
                kind: .html, title: "Session explainer",
                code: "<<<<<<< SEARCH\na\n=======\nb\n>>>>>>> REPLACE", closed: true, patch: true))
        guard case .artifact(.svg, _, _, _, true) = blocks("```Artifact-Patch svg title=Logo\nx\n```").first else {
            return XCTFail("an SVG patch")
        }
        // A patch to no page in particular, or in a language that doesn't
        // render, is only code.
        for source in ["```html artifact-patch\nx\n```", "```python artifact-patch title=X\nx\n```"] {
            guard case .codeBlock = blocks(source).first else {
                return XCTFail("not a code block: \(source)")
            }
        }
    }

    func testArtifactsKnowWhenTheirFenceClosed() {
        XCTAssertEqual(artifact("```html artifact\n<p>x</p>")?.3, false)
        XCTAssertEqual(artifact("```html artifact\n<p>x</p>\n``")?.3, false)
        XCTAssertEqual(artifact("```html artifact\n<p>x</p>\n```")?.3, true)
        // A longer opening fence needs a closing one as long.
        XCTAssertEqual(artifact("````html artifact\n```\n")?.3, false)
        XCTAssertEqual(artifact("~~~html artifact\nx\n~~~~\n")?.3, true)
        // After other blocks, the fence's own lines decide.
        guard
            case .artifact(_, _, _, let closed, _) = blocks("intro\n\n```html artifact\nx\n```\n\nafter").dropFirst()
                .first
        else { return XCTFail("no artifact after the intro") }
        XCTAssertTrue(closed)
        // Inside a quote, the markers before the fences don't count.
        guard case .blockquote(let children) = blocks("> ```html artifact\n> <p>x</p>\n> ```\n").first,
            case .artifact(_, _, _, true, _) = children.first
        else { return XCTFail("no closed artifact in the quote") }
    }

    /// cmark hands over the whole info string; only its first word names
    /// the language, as on the desktop.
    func testCodeBlockLanguageIsTheInfoStringsFirstWord() {
        XCTAssertEqual(
            blocks("```rust title=main.rs\nfn main() {}\n```"), [.codeBlock(language: "rust", code: "fn main() {}")])
        XCTAssertEqual(blocks("```\nplain\n```"), [.codeBlock(language: nil, code: "plain")])
    }

    func testTitlesFallBackToThePageThenTheKind() {
        XCTAssertEqual(
            ArtifactFence.pageTitle("<html><head><TITLE>\n  Sorting &amp; searching </TITLE>"), "Sorting & searching")
        XCTAssertNil(ArtifactFence.pageTitle("<title></title>"))
        XCTAssertNil(ArtifactFence.pageTitle("<title>never closed"))
        XCTAssertEqual(ArtifactFence.pageTitle("<title>Ünïcode İ</title>"), "Ünïcode İ")
        XCTAssertEqual(ArtifactFence.displayTitle(kind: .html, title: "Named", code: "<title>Page</title>"), "Named")
        XCTAssertEqual(ArtifactFence.displayTitle(kind: .html, title: nil, code: "<title>Page</title>"), "Page")
        XCTAssertEqual(ArtifactFence.displayTitle(kind: .svg, title: nil, code: "<svg/>"), "SVG image")
    }

    func testArtifactsAreTheirOwnRowsAndCommentAsTheirSource() {
        let block = MDBlock.artifact(kind: .html, title: "Demo", code: "<p>x</p>", closed: true)
        XCTAssertFalse(TranscriptTextStyle.isProse(block))
        XCTAssertEqual(block.commentText, "<p>x</p>")
    }

    func testSvgPagesWrapTheImageAndHtmlStaysAsWritten() {
        let svg = ArtifactViewer.document(for: ArtifactPage(kind: .svg, title: "Logo", code: "<svg/>"))
        XCTAssertTrue(svg.hasPrefix("<!doctype html>"))
        XCTAssertTrue(svg.contains("<body><svg/></body>"))
        let html = ArtifactViewer.document(for: ArtifactPage(kind: .html, title: "Page", code: "<p>x</p>"))
        XCTAssertEqual(html, "<p>x</p>")
    }

    // MARK: - Backdrop color parsing & luminance

    func testBackdropColorParsingAndLuminance() throws {
        let white = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("#ffffff"))
        XCTAssertEqual(white.alpha, 1, accuracy: 0.001)
        XCTAssertEqual(white.backdrop.luminance, 1.0, accuracy: 0.001)
        XCTAssertTrue(white.backdrop.isLight)

        let warmPaper = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("#f6f2e9"))
        XCTAssertTrue(warmPaper.backdrop.isLight)
        XCTAssertGreaterThan(warmPaper.backdrop.luminance, 0.9)

        let deepBlue = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("#1e3a8a"))
        XCTAssertFalse(deepBlue.backdrop.isLight)
        XCTAssertLessThan(deepBlue.backdrop.luminance, 0.3)

        let pureBlack = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("#000"))
        XCTAssertEqual(pureBlack.backdrop.luminance, 0.0, accuracy: 0.001)
        XCTAssertFalse(pureBlack.backdrop.isLight)

        let rgbComma = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("rgb(246, 242, 233)"))
        XCTAssertEqual(rgbComma.backdrop.red, warmPaper.backdrop.red, accuracy: 0.002)
        XCTAssertEqual(rgbComma.backdrop.green, warmPaper.backdrop.green, accuracy: 0.002)
        XCTAssertEqual(rgbComma.backdrop.blue, warmPaper.backdrop.blue, accuracy: 0.002)

        let rgbaSpace = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("rgba(30 58 138 / 50%)"))
        XCTAssertEqual(rgbaSpace.alpha, 0.5, accuracy: 0.001)
        XCTAssertFalse(rgbaSpace.backdrop.isLight)

        let srgb = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("color(srgb 0.1 0.15 0.2)"))
        XCTAssertEqual(srgb.alpha, 1, accuracy: 0.001)
        XCTAssertFalse(srgb.backdrop.isLight)

        let transparent = try XCTUnwrap(ArtifactBackdrop.parseCSSColor("rgba(0, 0, 0, 0)"))
        XCTAssertEqual(transparent.alpha, 0, accuracy: 0.001)

        XCTAssertEqual(ArtifactBackdrop.parseCSSColor("transparent")?.alpha, 0)
        XCTAssertEqual(ArtifactBackdrop.parseCSSColor("navy")?.backdrop.isLight, false)
        XCTAssertNil(ArtifactBackdrop.parseCSSColor("not-a-color"))
    }

    func testBackdropResolutionPriorityAndTransparentFallback() {
        // 1. `<meta name="theme-color">` wins over top element & body.
        let themeWins = ArtifactBackdrop.resolve(
            themeColor: "#1e3a8a",
            topElementColors: ["rgb(255, 255, 255)"],
            bodyColor: "rgb(255, 255, 255)",
            documentElementColor: "rgb(255, 255, 255)")
        XCTAssertFalse(themeWins.isLight)
        XCTAssertEqual(themeWins.blue, 0x8A / 255.0, accuracy: 0.002)

        // 2. Top element bubbles past transparent layers to first opaque ancestor.
        let topBanner = ArtifactBackdrop.resolve(
            themeColor: nil,
            topElementColors: ["rgba(0, 0, 0, 0)", "transparent", "rgb(15, 23, 42)"],
            bodyColor: "rgb(255, 255, 255)",
            documentElementColor: "rgba(0, 0, 0, 0)")
        XCTAssertFalse(topBanner.isLight)
        XCTAssertEqual(topBanner.red, 15.0 / 255.0, accuracy: 0.002)

        // 3. Semi-transparent overlay composites over underlying body color.
        let overlay = ArtifactBackdrop.resolve(
            themeColor: "",
            topElementColors: ["rgba(0, 0, 0, 0.8)"],
            bodyColor: "rgb(255, 255, 255)",
            documentElementColor: nil)
        XCTAssertFalse(overlay.isLight)
        XCTAssertEqual(overlay.red, 0.2, accuracy: 0.01)

        // 4. All transparent falls back to default `#ffffff`.
        let fallbackWhite = ArtifactBackdrop.resolve(
            themeColor: nil,
            topElementColors: ["rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)"],
            bodyColor: "rgba(0, 0, 0, 0)",
            documentElementColor: "rgba(0, 0, 0, 0)")
        XCTAssertEqual(fallbackWhite, .white)
        XCTAssertTrue(fallbackWhite.isLight)

        // 5. Invalid theme-color falls through to body color.
        let warmBody = ArtifactBackdrop.resolve(
            themeColor: "invalid-value",
            topElementColors: ["rgba(0, 0, 0, 0)"],
            bodyColor: "rgb(246, 242, 233)",
            documentElementColor: nil)
        XCTAssertTrue(warmBody.isLight)
        XCTAssertEqual(warmBody.blue, 233.0 / 255.0, accuracy: 0.002)
    }

    func testInitialBackdropGuessPreventsDarkPageWhiteFlash() {
        let darkAwareHTML = ArtifactPage(
            kind: .html,
            title: "Binary search",
            code: "<style>:root { color-scheme: light dark; } body { background: Canvas; }</style>")
        XCTAssertFalse(
            ArtifactBackdrop.initialGuess(for: darkAwareHTML, svgBackdrop: .light, appIsDark: true).isLight)
        XCTAssertTrue(
            ArtifactBackdrop.initialGuess(for: darkAwareHTML, svgBackdrop: .light, appIsDark: false).isLight)

        let explicitDarkHTML = ArtifactPage(
            kind: .html,
            title: "Dark deck",
            code: "<style>body { margin: 0; background: #0b0b0c; color: #fff; }</style>")
        XCTAssertFalse(
            ArtifactBackdrop.initialGuess(for: explicitDarkHTML, svgBackdrop: .light, appIsDark: false).isLight)

        let themeMetaHTML = ArtifactPage(
            kind: .html,
            title: "Brand",
            code: ##"<head><meta name="theme-color" content="#1e3a8a"></head><body></body>"##)
        XCTAssertFalse(
            ArtifactBackdrop.initialGuess(for: themeMetaHTML, svgBackdrop: .light, appIsDark: false).isLight)

        let svg = ArtifactPage(kind: .svg, title: "Diagram", code: "<svg/>")
        XCTAssertTrue(ArtifactBackdrop.initialGuess(for: svg, svgBackdrop: .light, appIsDark: true).isLight)
        XCTAssertFalse(ArtifactBackdrop.initialGuess(for: svg, svgBackdrop: .dark, appIsDark: false).isLight)
        XCTAssertFalse(ArtifactBackdrop.initialGuess(for: svg, svgBackdrop: .checkerboard, appIsDark: true).isLight)
        XCTAssertTrue(ArtifactBackdrop.initialGuess(for: svg, svgBackdrop: .checkerboard, appIsDark: false).isLight)
    }

    // MARK: - SVG multi-backdrop wrappers & source metrics

    func testSvgDocumentSupportsLightDarkCheckerboardAndPinchZoom() {
        let page = ArtifactPage(kind: .svg, title: "Chart", code: "<svg viewBox=\"0 0 10 10\"/>")

        let light = ArtifactViewer.document(for: page, svgBackdrop: .light)
        XCTAssertTrue(light.hasPrefix("<!doctype html>"))
        XCTAssertTrue(light.contains("background:#ffffff;"))
        XCTAssertTrue(light.contains("maximum-scale=5"))
        XCTAssertTrue(light.contains("<body><svg viewBox=\"0 0 10 10\"/></body>"))

        let dark = ArtifactViewer.document(for: page, svgBackdrop: .dark)
        XCTAssertTrue(dark.contains("background:#141416;"))
        XCTAssertTrue(dark.contains("<body><svg viewBox=\"0 0 10 10\"/></body>"))

        let checkerLight = ArtifactViewer.document(for: page, svgBackdrop: .checkerboard, appIsDark: false)
        XCTAssertTrue(checkerLight.contains("conic-gradient"))
        XCTAssertTrue(checkerLight.contains("#f4f4f6"))

        let checkerDark = ArtifactViewer.document(for: page, svgBackdrop: .checkerboard, appIsDark: true)
        XCTAssertTrue(checkerDark.contains("conic-gradient"))
        XCTAssertTrue(checkerDark.contains("#1c1c20"))

        let html = ArtifactPage(kind: .html, title: "Doc", code: "<main>Hello</main>")
        XCTAssertEqual(ArtifactViewer.document(for: html, svgBackdrop: .dark), "<main>Hello</main>")
    }

    func testSourceMetricsSummaryFormatsKindLinesAndBytes() {
        let single = ArtifactSourceMetrics.summary(kind: .svg, code: "<svg/>")
        XCTAssertTrue(single.hasPrefix("SVG · 1 line · "))

        let multi = ArtifactSourceMetrics.summary(
            kind: .html, code: "<!doctype html>\n<html>\n<body>hi</body>\n</html>")
        XCTAssertTrue(multi.hasPrefix("HTML · 4 lines · "))
    }
}
