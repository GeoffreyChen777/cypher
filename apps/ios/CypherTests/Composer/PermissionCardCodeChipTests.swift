// The permission card's code and marked spans sit on the transcript's
// inline-code box (InlineCode.swift): the same room beside the code, the same
// rounded box, never a square run background, and the text copies as
// written. Twin of the desktop's permission_draw.rs
// `code_is_a_rounded_padded_box_like_the_transcripts`.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class PermissionCardCodeChipTests: XCTestCase {
    private typealias Span = PermissionCardModel.Span

    private func pieces(_ spans: [Span], code: Bool = false) -> [InlineCodeText.Piece] {
        InlineCodeText.withRoom(
            PermissionCardModel.pieces(spans, size: 14, code: code, muted: false) { Theme.sans($0) })
    }

    private func string(_ pieces: [InlineCodeText.Piece]) -> String {
        pieces.map { String($0.text.characters) }.joined()
    }

    private func lastKern(_ piece: InlineCodeText.Piece) -> CGFloat? {
        guard let last = piece.text.characters.indices.last else { return nil }
        return piece.text[last..<piece.text.endIndex].kern
    }

    func testCodeGetsTheTranscriptsRoomAndNoSquareWash() {
        // "Read credentials file `.env`"
        let title = pieces([Span(text: "Read credentials file ", style: .plain), Span(text: ".env", style: .code)])
        XCTAssertEqual(string(title), "Read credentials file .env")
        XCTAssertNil(title[0].code)
        XCTAssertNotNil(title[1].code)
        XCTAssertEqual(lastKern(title[0]), InlineCodeBox.padX)
        XCTAssertEqual(lastKern(title[1]), InlineCodeBox.padX)
        // "`.env` · in project"
        let target = pieces([Span(text: ".env", style: .code), Span(text: " · in project", style: .plain)])
        XCTAssertEqual(string(target), ".env · in project")
        XCTAssertEqual(lastKern(target[0]), InlineCodeBox.padX)
        XCTAssertNil(lastKern(target[1]))
        for piece in title + target {
            XCTAssertTrue(piece.text.runs.allSatisfy { $0.backgroundColor == nil })
        }
    }

    /// Text that starts with code is set in by the box's padding, so its box
    /// starts at the text's edge instead of hanging past it (desktop
    /// `CodeWashes::lead_inset`); text that starts with prose is not.
    func testTextThatStartsWithCodeIsSetInByThePadding() {
        let raw = { (spans: [Span]) in
            PermissionCardModel.pieces(spans, size: 14, code: false, muted: false) { Theme.sans($0) }
        }
        let target = raw([Span(text: ".env", style: .code), Span(text: " · in project", style: .plain)])
        XCTAssertEqual(InlineCodeText.leadingInset(target), InlineCodeBox.padX)
        let mark = raw([Span(text: "registry.npmjs.org", style: .mark("domain"))])
        XCTAssertEqual(InlineCodeText.leadingInset(mark), InlineCodeBox.padX)
        let title = raw([Span(text: "Read credentials file ", style: .plain), Span(text: ".env", style: .code)])
        XCTAssertEqual(InlineCodeText.leadingInset(title), 0)
        // Inside a monospace base code doesn't wash, so nothing is set in.
        let details = PermissionCardModel.pieces(
            [Span(text: "cat .env", style: .code)], size: 14, code: true, muted: false
        ) { Theme.sans($0) }
        XCTAssertEqual(InlineCodeText.leadingInset(details), 0)
    }

    /// The transcript: a paragraph that starts with inline code is set in by
    /// `padX` on its first line, so the box keeps its left padding inside
    /// the view (it was cut off at the view's edge); other paragraphs keep
    /// no indent, and one already set in further is left alone.
    func testATranscriptParagraphThatStartsWithCodeIsSetIn() throws {
        let text = NSMutableAttributedString()
        let wash: [NSAttributedString.Key: Any] = [.cypherInlineCode: UIColor.gray]
        text.append(NSAttributedString(string: "cargo test", attributes: wash))
        text.append(NSAttributedString(string: " runs it.\nThen "))
        text.append(NSAttributedString(string: "fmt", attributes: wash))
        text.append(NSAttributedString(string: "\n"))
        text.append(NSAttributedString(string: "npm", attributes: wash))
        let base = NSMutableParagraphStyle()
        base.minimumLineHeight = 22
        text.addAttribute(.paragraphStyle, value: base, range: NSRange(location: 0, length: text.length))
        let indented = NSMutableParagraphStyle()
        indented.firstLineHeadIndent = 20
        let last = (text.string as NSString).range(of: "npm")
        text.addAttribute(.paragraphStyle, value: indented, range: last)
        InlineCodeBox.setInLeadingCode(text)
        let indent = { (at: Int) in
            (text.attribute(.paragraphStyle, at: at, effectiveRange: nil) as? NSParagraphStyle)?.firstLineHeadIndent
        }
        XCTAssertEqual(indent(0), InlineCodeBox.padX)
        XCTAssertEqual(
            (text.attribute(.paragraphStyle, at: 0, effectiveRange: nil) as? NSParagraphStyle)?.minimumLineHeight, 22)
        XCTAssertEqual(indent((text.string as NSString).range(of: "Then").location), 0)
        XCTAssertEqual(indent(last.location), 20)

        // Through the transcript's own builder (which sets each paragraph's
        // style itself): a paragraph that starts with code is set in, the
        // next one is not, and a list item's marker line keeps its indent.
        let prose = TranscriptTextStyle.prose(
            MarkdownParser.parse("`registry_reconnect` flakes.\n\nThen `fmt`.\n\n- `npm` item").map(\.block))
        let built = { (needle: String) -> NSParagraphStyle? in
            let at = (prose.string as NSString).range(of: needle).location
            return prose.attribute(.paragraphStyle, at: at, effectiveRange: nil) as? NSParagraphStyle
        }
        let first = try XCTUnwrap(built("registry_reconnect"))
        XCTAssertEqual(first.firstLineHeadIndent, first.headIndent + InlineCodeBox.padX)
        let then = try XCTUnwrap(built("Then"))
        XCTAssertEqual(then.firstLineHeadIndent, then.headIndent)
        let item = try XCTUnwrap(built("npm"))
        XCTAssertLessThan(item.firstLineHeadIndent, item.headIndent, "the marker line is untouched")
    }

    func testInsideAMonospaceBaseOnlyMarksWash() {
        let details = pieces(
            [
                Span(text: "cat ", style: .code), Span(text: ".env", style: .mark("credential")),
                Span(text: " | head", style: .code),
            ],
            code: true)
        XCTAssertEqual(string(details), "cat .env | head")
        XCTAssertEqual(details.map { $0.code != nil }, [false, true, false])
        XCTAssertEqual(lastKern(details[0]), InlineCodeBox.padX)
        XCTAssertEqual(lastKern(details[1]), InlineCodeBox.padX)
        XCTAssertTrue(details.allSatisfy { piece in piece.text.runs.allSatisfy { $0.backgroundColor == nil } })
    }

    func testTheSharedBoxIsPaddedAndKeepsItsLeftPadAtALinesStart() {
        let line = CGRect(x: 0, y: 0, width: 300, height: 22)
        let box = InlineCodeBox.lineBox(
            line: line, baseline: 17, glyphs: 0...30, pointSize: 12, capHeight: 8.5)
        XCTAssertEqual(box.height, (12 * InlineCodeBox.heightEm).rounded())
        // The transcript's text view clips at its edge; the card's renderer
        // has room past it, so code that starts a line keeps its padding.
        XCTAssertEqual(InlineCodeBox.padded([box], within: 0...300).first?.minX, 0)
        XCTAssertEqual(InlineCodeBox.padded([box], within: -4...304).first?.minX, -InlineCodeBox.padX)
        // A run over two lines: both lines padded left, only the first right.
        let two = InlineCodeBox.padded([box, box.offsetBy(dx: 0, dy: 22)], within: -100...400)
        XCTAssertEqual(two.map(\.width), [30 + 2 * InlineCodeBox.padX, 30 + InlineCodeBox.padX])
    }

    /// Drawn: the box reaches past the code on the left (padding) and its
    /// corners are rounded (the box's own corner pixel is not painted).
    func testTheRendererPaintsARoundedPaddedBox() throws {
        let spans = [Span(text: ".env", style: .code), Span(text: " · in project", style: .plain)]
        let view = InlineCodeText.text(
            PermissionCardModel.pieces(spans, size: 14, code: false, muted: false) { Theme.sans($0) }
        )
        .foregroundStyle(Color.clear)
        .textRenderer(InlineCodeRenderer(color: Color(red: 1, green: 0, blue: 0)))
        .padding(20)
        .background(Color.white)
        let renderer = ImageRenderer(content: view)
        renderer.scale = 2
        let image = try XCTUnwrap(renderer.cgImage)
        let pixels = try Pixels(image)
        let red = pixels.points { r, g, b in r > 200 && g < 80 && b < 80 }
        XCTAssertFalse(red.isEmpty, "no box painted")
        let minX = try XCTUnwrap(red.map(\.x).min())
        let minY = try XCTUnwrap(red.map(\.y).min())
        let maxY = try XCTUnwrap(red.map(\.y).max())
        // The text starts at 20 pt (40 px): the box starts padX before it.
        XCTAssertEqual(CGFloat(minX) / 2, 20 - InlineCodeBox.padX, accuracy: 1)
        // Rounded: the bounding box's corners stay unpainted.
        XCTAssertFalse(red.contains(Pixels.Point(x: minX, y: minY)))
        XCTAssertFalse(red.contains(Pixels.Point(x: minX, y: maxY)))
        // One line, one box: the box is far shorter than wide.
        XCTAssertLessThan(maxY - minY, 2 * 20)
    }
}

/// Screenshots of real cards from the vectors with their code boxes, light
/// and dark, for a reviewer to look at (not an assertion). Skipped unless the
/// run sets `TEST_RUNNER_CYPHER_SNAPSHOT_DIR=<host folder>`.
@MainActor
final class PermissionCardCodeChipSnapshots: XCTestCase {
    private func card(_ prefix: String) throws -> PermissionCard {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/permission-card-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        let row = try XCTUnwrap(cases.first { ($0["name"] as? String)?.hasPrefix(prefix) == true }, prefix)
        let question = try JSONDecoder().decode(
            UserInputQuestion.self,
            from: JSONSerialization.data(
                withJSONObject: [
                    "id": "q", "header": "Permission", "question": try XCTUnwrap(row["question"] as? String),
                    "options": try XCTUnwrap(row["options"] as? [String]),
                    "permission": try XCTUnwrap(row["permission"]),
                ] as [String: Any]))
        return try XCTUnwrap(question.permission?.card, prefix)
    }

    func testCardsWithCode() throws {
        guard let path = ProcessInfo.processInfo.environment["CYPHER_SNAPSHOT_DIR"], !path.isEmpty else {
            throw XCTSkip("set TEST_RUNNER_CYPHER_SNAPSHOT_DIR to write the screenshots")
        }
        let dir = URL(fileURLWithPath: path)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        for (name, prefix) in [
            ("env", "credentials read"), ("delete", "outside delete: one folder"), ("push", "push to main"),
        ] {
            let model = PermissionCardModel(try card(prefix))
            for scheme in [ColorScheme.light, .dark] {
                let view = PermissionCardSections(
                    model: model, showsTitle: true, showsHeading: true, sans: { Theme.sans($0, weight: $1) },
                    plate: { AnyView($0.padding(10).background(Theme.text.opacity(0.04))) }
                )
                .padding(16)
                .frame(width: 402, alignment: .topLeading)
                .frame(maxHeight: .infinity, alignment: .top)
                .background(Theme.bg)
                .preferredColorScheme(scheme)
                let window = UIWindow(windowScene: scene)
                window.frame = CGRect(x: 0, y: 0, width: 402, height: 520)
                window.rootViewController = UIHostingController(rootView: view)
                window.makeKeyAndVisible()
                RunLoop.main.run(until: Date().addingTimeInterval(0.6))
                let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
                    window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
                }
                let file = dir.appendingPathComponent("perm-chips-\(name)-\(scheme == .dark ? "dark" : "light").png")
                try XCTUnwrap(image.pngData()).write(to: file)
                window.isHidden = true
            }
        }
    }
}

/// An image's RGBA pixels, to look for painted points.
private struct Pixels {
    struct Point: Hashable {
        var x: Int
        var y: Int
    }

    let width: Int
    let height: Int
    let data: [UInt8]

    init(_ image: CGImage) throws {
        let width = image.width
        let height = image.height
        self.width = width
        self.height = height
        var data = [UInt8](repeating: 0, count: width * height * 4)
        let space = CGColorSpaceCreateDeviceRGB()
        let drawn = data.withUnsafeMutableBytes { bytes -> Bool in
            guard
                let context = CGContext(
                    data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8,
                    bytesPerRow: width * 4, space: space,
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        guard drawn else { throw XCTSkip("no bitmap context") }
        self.data = data
    }

    func points(_ match: (UInt8, UInt8, UInt8) -> Bool) -> Set<Point> {
        var out = Set<Point>()
        for y in 0..<height {
            for x in 0..<width {
                let at = (y * width + x) * 4
                if match(data[at], data[at + 1], data[at + 2]) { out.insert(Point(x: x, y: y)) }
            }
        }
        return out
    }
}
