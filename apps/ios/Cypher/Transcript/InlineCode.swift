// Inline code in transcript text (desktop markdown/render.rs inline code):
// code type at `Theme.codeScale` of the prose, in the body ink, on a rounded
// neutral wash. The wash is set apart by shape, not color, and is painted
// under the text, so it never changes the line height.

import SwiftUI
import UIKit

/// The box under a run of inline code: `heightEm` of the code's own size,
/// centered on the code's cap height, `padX` past its glyphs on either side.
///
/// The text holds the room the box needs beside it — a kern of `padX` on the
/// prose character before the code and on the code's last character — so
/// the box never reaches into the prose around it, the spaces either side
/// stay whole, and a copy holds the code as written.
enum InlineCodeBox {
    /// The box's height, in em of the code: 15 pt on 14 pt prose (code
    /// 12.04 pt). TextKit sets a line's text low (a 22 pt line has its
    /// baseline at 18), and a 15 pt box centered on the code's cap height
    /// ends near 21, inside the line, so the last line never clips.
    nonisolated static let heightEm: CGFloat = 1.25
    /// How far the box reaches past the code's glyphs, in pt (render.rs
    /// `INLINE_CODE_PAD_X`).
    nonisolated static let padX: CGFloat = 4
    /// The box's corner radius, in pt.
    nonisolated static let radius = MD.inlineCodeRadius

    /// Give inline code at `code` in `text` its room: a `padX` kern on the
    /// character before it (when that is prose on the same line) and on its
    /// own last character.
    static func addRoom(_ text: NSMutableAttributedString, code: NSRange, afterProse: Bool) {
        guard code.length > 0 else { return }
        let string = text.string as NSString
        if afterProse, code.location > 0 {
            let before = code.location - 1
            let isBreak = string.character(at: before) == 0x0A
            let kerned = text.attribute(.kern, at: before, effectiveRange: nil) != nil
            if !isBreak, !kerned {
                text.addAttribute(.kern, value: padX, range: NSRange(location: before, length: 1))
            }
        }
        // The last character's whole UTF-16 sequence, so a surrogate pair
        // stays one kerned character.
        let last = string.rangeOfComposedCharacterSequence(at: NSMaxRange(code) - 1)
        text.addAttribute(.kern, value: padX, range: last)
    }

    /// Set in the first line of every paragraph of `text` (within `range`,
    /// all of it by default) that starts with inline code by `padX` past the
    /// paragraph's own text edge (its `headIndent`), so the code's box starts
    /// at that edge with its left padding inside the view rather than cut
    /// off by the view's edge. A paragraph whose first line is set in that
    /// far already (a list item's marker line) is left alone, and a line
    /// that wraps onto code mid-paragraph is not set in. The permission card
    /// sets its text in the same way (`InlineCodeText.leadingInset`).
    static func setInLeadingCode(_ text: NSMutableAttributedString, in range: NSRange? = nil) {
        let string = text.string as NSString
        let range = range ?? NSRange(location: 0, length: string.length)
        var at = range.location
        while at < NSMaxRange(range) {
            let paragraph = NSIntersectionRange(string.paragraphRange(for: NSRange(location: at, length: 0)), range)
            guard paragraph.length > 0 else { break }
            at = NSMaxRange(paragraph)
            guard text.attribute(.cypherInlineCode, at: paragraph.location, effectiveRange: nil) != nil else {
                continue
            }
            let current =
                text.attribute(.paragraphStyle, at: paragraph.location, effectiveRange: nil)
                as? NSParagraphStyle
            let edge = current?.headIndent ?? 0
            guard (current?.firstLineHeadIndent ?? 0) < edge + padX else { continue }
            let style =
                (current?.mutableCopy() as? NSMutableParagraphStyle) ?? NSMutableParagraphStyle()
            style.firstLineHeadIndent = edge + padX
            text.addAttribute(.paragraphStyle, value: style, range: paragraph)
        }
    }

    /// The box around `code` (a whole run of inline code), one per line it
    /// spans, in the container's coordinates: `heightEm` of the code's size,
    /// centered on its cap height but kept inside its line, `padX` past its
    /// glyphs (the last character's kern already holds the right one), and
    /// never outside the container.
    nonisolated static func boxes(
        _ layout: NSLayoutManager, storage: NSTextStorage, container: NSTextContainer, code: NSRange
    ) -> [CGRect] {
        guard code.length > 0,
            let font = storage.attribute(.font, at: code.location, effectiveRange: nil) as? UIFont
        else { return [] }
        let glyphs = layout.glyphRange(forCharacterRange: code, actualCharacterRange: nil)
        var lines: [CGRect] = []
        layout.enumerateLineFragments(forGlyphRange: glyphs) { line, _, _, lineGlyphs, _ in
            let part = NSIntersectionRange(lineGlyphs, glyphs)
            guard part.length > 0 else { return }
            let rect = layout.boundingRect(forGlyphRange: part, in: container)
            let baseline = line.minY + layout.location(forGlyphAt: part.location).y
            lines.append(
                lineBox(
                    line: line, baseline: baseline, glyphs: rect.minX...rect.maxX, pointSize: font.pointSize,
                    capHeight: font.capHeight))
        }
        let width = container.size.width > 0 ? container.size.width : .greatestFiniteMagnitude
        return padded(lines, within: 0...width)
    }

    /// The box on one line, before its padding: `heightEm` of the code's
    /// `pointSize`, centered on its cap height above `baseline` but kept
    /// inside `line`, spanning the code's `glyphs` (left to right). The one
    /// geometry for any text layout that lays the code out: TextKit's here,
    /// SwiftUI's in `InlineCodeRenderer` (the permission card).
    nonisolated static func lineBox(
        line: CGRect, baseline: CGFloat, glyphs: ClosedRange<CGFloat>, pointSize: CGFloat, capHeight: CGFloat
    ) -> CGRect {
        let height = (pointSize * heightEm).rounded()
        var top = baseline - capHeight / 2 - height / 2
        top = max(line.minY, min(top, line.maxY - height))
        return CGRect(x: glyphs.lowerBound, y: top, width: glyphs.upperBound - glyphs.lowerBound, height: height)
    }

    /// One run of code's line boxes (`lineBox`, first line first) with their
    /// padding: `padX` past the glyphs on the left of every line and on the
    /// right of every line but the last (whose last character's kern holds
    /// it), never outside `bounds` (horizontally).
    nonisolated static func padded(_ lines: [CGRect], within bounds: ClosedRange<CGFloat>) -> [CGRect] {
        lines.enumerated().map { ix, rect in
            let left = max(bounds.lowerBound, rect.minX - padX)
            let right = min(bounds.upperBound, rect.maxX + (ix == lines.count - 1 ? 0 : padX))
            return CGRect(x: left, y: rect.minY, width: max(0, right - left), height: rect.height)
        }
    }

    /// Paint the box under each run of inline code in `characters`, in the
    /// wash color the run carries (`.cypherInlineCode`), edges snapped to the
    /// device's pixels.
    nonisolated static func paint(
        _ layout: NSLayoutManager, storage: NSTextStorage, container: NSTextContainer,
        characters: NSRange, origin: CGPoint
    ) {
        let all = NSRange(location: 0, length: storage.length)
        let scale = UIGraphicsGetCurrentContext().map { abs($0.userSpaceToDeviceSpaceTransform.a) } ?? 1
        let snap = { (value: CGFloat) in (value * scale).rounded() / scale }
        var painted = Set<Int>()
        storage.enumerateAttribute(.cypherInlineCode, in: characters) { value, range, _ in
            guard let color = value as? UIColor else { return }
            // A redraw may cover part of a run; its box is the whole run's.
            var code = NSRange()
            _ = storage.attribute(.cypherInlineCode, at: range.location, longestEffectiveRange: &code, in: all)
            guard painted.insert(code.location).inserted else { return }
            color.setFill()
            for box in boxes(layout, storage: storage, container: container, code: code) {
                let box = box.offsetBy(dx: origin.x, dy: origin.y)
                let rect = CGRect(
                    x: snap(box.minX), y: snap(box.minY),
                    width: snap(box.maxX) - snap(box.minX), height: snap(box.maxY) - snap(box.minY))
                UIBezierPath(roundedRect: rect, cornerRadius: radius).fill()
            }
        }
    }
}

// MARK: - The same box in a SwiftUI `Text`

/// Marks a piece of a SwiftUI `Text` as inline code for `InlineCodeRenderer`:
/// which run of code it belongs to (adjacent pieces of one run share it) and
/// the code font's metrics the box is centered by.
struct InlineCodeWash: TextAttribute {
    var run: Int
    var pointSize: CGFloat
    var capHeight: CGFloat
}

/// Inline code inside a SwiftUI `Text` (the permission card's code and
/// marked spans), boxed exactly as `InlineCodeBox` boxes it in the
/// transcript: the same room in the text, the same box per line, painted
/// under the glyphs.
enum InlineCodeText {
    /// A piece of the text: washed with `code` (the code font) or not.
    struct Piece: Equatable {
        var text: AttributedString
        var code: UIFont?
    }

    /// The pieces with the room inline code needs beside it, as
    /// `InlineCodeBox.addRoom` gives it in the transcript: a `padX` kern on
    /// the unwashed character before a run of code (not a line break) and
    /// on the run's last character. Adjacent washed pieces are one run. The
    /// characters never change, so a copy holds the text as written.
    static func withRoom(_ pieces: [Piece]) -> [Piece] {
        var out = pieces.filter { !$0.text.characters.isEmpty }
        for ix in out.indices where out[ix].code != nil {
            let endsRun = ix + 1 == out.count || out[ix + 1].code == nil
            if endsRun, let last = out[ix].text.characters.indices.last {
                out[ix].text[last..<out[ix].text.endIndex].kern = InlineCodeBox.padX
            }
            let startsRun = ix > 0 && out[ix - 1].code == nil
            if startsRun, let before = out[ix - 1].text.characters.indices.last,
                out[ix - 1].text.characters[before] != "\n",
                out[ix - 1].text[before..<out[ix - 1].text.endIndex].kern == nil
            {
                out[ix - 1].text[before..<out[ix - 1].text.endIndex].kern = InlineCodeBox.padX
            }
        }
        return out
    }

    /// How far a text of these pieces is set in from its edge: `padX` when
    /// it starts with a washed piece, so that box starts at the text's edge
    /// with its padding inside it instead of hanging past the edge (the
    /// permission card's value column; desktop `CodeWashes::lead_inset`),
    /// else 0.
    static func leadingInset(_ pieces: [Piece]) -> CGFloat {
        guard let first = pieces.first(where: { !$0.text.characters.isEmpty }), first.code != nil else { return 0 }
        return InlineCodeBox.padX
    }

    /// The pieces as one `Text`, code marked for `InlineCodeRenderer`; draw
    /// it with `.textRenderer(InlineCodeRenderer())`.
    static func text(_ pieces: [Piece]) -> Text {
        var run = 0
        var previousCode = false
        var result: Text?
        for piece in withRoom(pieces) {
            var text = Text(piece.text)
            if let code = piece.code {
                if !previousCode { run += 1 }
                text = text.customAttribute(
                    InlineCodeWash(run: run, pointSize: code.pointSize, capHeight: code.capHeight))
            }
            previousCode = piece.code != nil
            result = result.map { Text("\($0)\(text)") } ?? text
        }
        return result ?? Text("")
    }
}

/// Paints the `InlineCodeBox` under each run of `InlineCodeWash` code in a
/// `Text`, then the text: one rounded box per line the run spans, from
/// `InlineCodeBox.lineBox` and `padded`, edges snapped to device pixels. The
/// box may reach `padX` past the text's edges (code that starts a line keeps
/// its left padding), which `displayPadding` makes room for.
struct InlineCodeRenderer: TextRenderer {
    var color: Color = Theme.inlineCodeWash

    var displayPadding: EdgeInsets {
        EdgeInsets(top: 0, leading: InlineCodeBox.padX, bottom: 0, trailing: InlineCodeBox.padX)
    }

    func draw(layout: Text.Layout, in context: inout GraphicsContext) {
        var lines: [Int: [CGRect]] = [:]
        var order: [Int] = []
        for line in layout {
            let bounds = line.typographicBounds
            var spans: [(wash: InlineCodeWash, minX: CGFloat, maxX: CGFloat)] = []
            for run in line {
                guard let wash = run[InlineCodeWash.self] else { continue }
                let rect = run.typographicBounds.rect
                if let ix = spans.firstIndex(where: { $0.wash.run == wash.run }) {
                    spans[ix].minX = min(spans[ix].minX, rect.minX)
                    spans[ix].maxX = max(spans[ix].maxX, rect.maxX)
                } else {
                    spans.append((wash, rect.minX, rect.maxX))
                }
            }
            for span in spans {
                if lines[span.wash.run] == nil { order.append(span.wash.run) }
                lines[span.wash.run, default: []].append(
                    InlineCodeBox.lineBox(
                        line: bounds.rect, baseline: bounds.origin.y, glyphs: span.minX...span.maxX,
                        pointSize: span.wash.pointSize, capHeight: span.wash.capHeight))
            }
        }
        let clip = context.clipBoundingRect
        let scale = max(1, context.environment.displayScale)
        let snap = { (value: CGFloat) in (value * scale).rounded() / scale }
        for run in order {
            for box in InlineCodeBox.padded(lines[run] ?? [], within: clip.minX...clip.maxX) {
                let rect = CGRect(
                    x: snap(box.minX), y: snap(box.minY),
                    width: snap(box.maxX) - snap(box.minX), height: snap(box.maxY) - snap(box.minY))
                context.fill(Path(roundedRect: rect, cornerRadius: InlineCodeBox.radius), with: .color(color))
            }
        }
        for line in layout { context.draw(line) }
    }
}
