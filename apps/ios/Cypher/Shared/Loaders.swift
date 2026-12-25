// Loaders + status indicators — ports of crates/ui/src/kit/loaders.rs.
//
// gradient-spin-pulse: a 3×3 cell grid with per-row "sunrise" tints; each cell
// pulses once per 750ms with phase = distance from bottom-center, so the wave
// travels upward. The mini variant (2×3) snakes clockwise around the perimeter
// and marks Working rows in lists.

import SwiftUI

enum GradientSpin {
    // GSPIN_ROW_TINTS: row0 cool blue, row1 amber, row2 pink.
    static let rowTints: [Color] = [
        Color(red: 0xB6 / 255, green: 0xD3 / 255, blue: 0xEF / 255),
        Color(red: 0xED / 255, green: 0xB1 / 255, blue: 0x85 / 255),
        Color(red: 0xF8 / 255, green: 0x88 / 255, blue: 0xA0 / 255),
    ]
    static let dim = 0.1

    /// Opacity keyframe (motion.rs gspin_opacity): full at 0, ease down to dim
    /// by 45%, hold to 92%, rise to full by 100%.
    static func opacity(phase: Double) -> Double {
        let p = phase.truncatingRemainder(dividingBy: 1)
        if p < 0.45 {
            let t = p / 0.45
            return 1 - (1 - dim) * (t * t * (3 - 2 * t))
        }
        if p < 0.92 { return dim }
        let t = (p - 0.92) / 0.08
        return dim + (1 - dim) * t
    }
}

/// 3×3 working indicator for the status strip (cell 2.5, arrow-up wave).
/// Drawn directly in `Canvas` so animation frames never diff SwiftUI
/// `VStack`/`HStack`/`ForEach` subgraphs.
struct WorkingSpinner: View {
    var cellSize: CGFloat = 2.5
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.pauseSpinnerAnimations) private var pauseSpinnerAnimations
    @Environment(\.panelSpinnerPauseGate) private var panelSpinnerPauseGate

    private static let distances: [[Double]] = (0..<3).map { row in
        (0..<3).map { col in
            let dx = Double(col - 1)
            let dy = Double(2 - row)
            return (dx * dx + dy * dy).squareRoot() / 2.5
        }
    }

    var body: some View {
        let gap = cellSize * 0.8
        let side = cellSize * 3 + gap * 2
        let paused = reduceMotion || pauseSpinnerAnimations || (panelSpinnerPauseGate?.isSliding == true)
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: paused)) { timeline in
            let t = paused ? 0 : timeline.date.timeIntervalSinceReferenceDate / Motion.gradientSpinPeriod
            Canvas { context, _ in
                for row in 0..<3 {
                    let color = GradientSpin.rowTints[row]
                    let y = CGFloat(row) * (cellSize + gap)
                    for col in 0..<3 {
                        let x = CGFloat(col) * (cellSize + gap)
                        let alpha = GradientSpin.opacity(phase: t - Self.distances[row][col])
                        context.fill(
                            Path(CGRect(x: x, y: y, width: cellSize, height: cellSize)),
                            with: .color(color.opacity(alpha)))
                    }
                }
            }
        }
        .frame(width: side, height: side)
    }
}

/// 2×3 mini spinner — cells snake clockwise around the perimeter ring
/// (loaders.rs mini_gradient_spinner). Used in session rows / tabs.
/// Drawn directly in `Canvas` so idle working indicators avoid per-frame
/// SwiftUI AttributeGraph & tuple-metadata churn.
struct MiniSpinner: View {
    var cellSize: CGFloat = 2.0
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.pauseSpinnerAnimations) private var pauseSpinnerAnimations
    @Environment(\.panelSpinnerPauseGate) private var panelSpinnerPauseGate

    // Perimeter phase offsets for a 2-wide × 3-tall grid, clockwise.
    private static let phases: [[Double]] = [
        [0.0 / 6.0, 1.0 / 6.0],
        [5.0 / 6.0, 2.0 / 6.0],
        [4.0 / 6.0, 3.0 / 6.0],
    ]

    var body: some View {
        let gap = cellSize * 0.8
        let width = cellSize * 2 + gap
        let height = cellSize * 3 + gap * 2
        let paused = reduceMotion || pauseSpinnerAnimations || (panelSpinnerPauseGate?.isSliding == true)
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: paused)) { timeline in
            let t = paused ? 0 : timeline.date.timeIntervalSinceReferenceDate / Motion.gradientSpinPeriod
            Canvas { context, _ in
                for row in 0..<3 {
                    let color = GradientSpin.rowTints[row]
                    let y = CGFloat(row) * (cellSize + gap)
                    for col in 0..<2 {
                        let x = CGFloat(col) * (cellSize + gap)
                        let alpha = GradientSpin.opacity(phase: t - Self.phases[row][col])
                        context.fill(
                            Path(CGRect(x: x, y: y, width: cellSize, height: cellSize)),
                            with: .color(color.opacity(alpha)))
                    }
                }
            }
        }
        .frame(width: width, height: height)
    }
}

/// cypher-pulse loading row: 5 cells, cosine wave, stagger 0.15/2.4
/// (loaders.rs:91).
struct CypherPulse: View {
    var cellSize: CGFloat = 6
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.pauseSpinnerAnimations) private var pauseSpinnerAnimations
    @Environment(\.panelSpinnerPauseGate) private var panelSpinnerPauseGate

    var body: some View {
        let gap = cellSize / 2
        let width = cellSize * 5 + gap * 4
        let paused = reduceMotion || pauseSpinnerAnimations || (panelSpinnerPauseGate?.isSliding == true)
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: paused)) { timeline in
            let t = paused ? 0 : timeline.date.timeIntervalSinceReferenceDate
            Canvas { context, _ in
                let baseColor = Theme.text
                let corner = cellSize * 0.25
                for ix in 0..<5 {
                    let raw = (t / Motion.cypherPulsePeriod - Double(ix) * (0.15 / 2.4))
                        .truncatingRemainder(dividingBy: 1)
                    let phase = raw < 0 ? raw + 1 : raw
                    let wave = (1 - cos(phase * 2 * .pi)) / 2
                    let scale = CGFloat(0.9 + 0.1 * wave)
                    let scaled = cellSize * scale
                    let inset = (cellSize - scaled) / 2
                    let x = CGFloat(ix) * (cellSize + gap) + inset
                    let rect = CGRect(x: x, y: inset, width: scaled, height: scaled)
                    context.fill(
                        Path(roundedRect: rect, cornerRadius: corner * scale),
                        with: .color(baseColor.opacity(0.08 + 0.92 * wave)))
                }
            }
        }
        .frame(width: width, height: cellSize)
    }
}

// MARK: - Transcript skeleton

/// Loading/settling placeholder in the transcript's own geometry — paragraph
/// clusters, a trailing user bubble, a tool chip — bottom-weighted like a real
/// conversation tail. Blocks breathe with a slight stagger; static under
/// reduced motion.
struct TranscriptSkeleton: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        GeometryReader { geo in
            let w = min(geo.size.width - 32, TranscriptView.maxContentWidth)
            TimelineView(.animation(paused: reduceMotion)) { timeline in
                let t = timeline.date.timeIntervalSinceReferenceDate
                VStack(alignment: .leading, spacing: 26) {
                    Spacer(minLength: 0)
                    paragraph(w, fractions: [0.92, 0.8, 0.55]).opacity(breathe(t, 0))
                    bubble(min(w * 0.6, 230)).opacity(breathe(t, 1))
                    paragraph(w, fractions: [0.85, 0.62]).opacity(breathe(t, 2))
                    chip(w * 0.7).opacity(breathe(t, 3))
                    paragraph(w, fractions: [0.9, 0.78, 0.42]).opacity(breathe(t, 4))
                }
                .padding(.horizontal, 16)
                // Clears the status strip + composer fade, like the real rows.
                .padding(.bottom, 56)
                // The transcript's centered column (its rows' 16pt inset
                // included), so a wide window doesn't fling the bubble right.
                .frame(maxWidth: TranscriptView.maxContentWidth + 32, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
    }

    /// 0.45→1 sine, 2s period, trailing blocks lag — reads as a soft wave
    /// rolling up the ghost conversation.
    private func breathe(_ t: TimeInterval, _ ix: Int) -> Double {
        guard !reduceMotion else { return 0.7 }
        let phase = t / 2 - Double(ix) * 0.12
        return 0.45 + 0.275 * (1 + sin(phase * 2 * .pi))
    }

    private func paragraph(_ width: CGFloat, fractions: [CGFloat]) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(Array(fractions.enumerated()), id: \.offset) { _, frac in
                RoundedRectangle(cornerRadius: 4)
                    .fill(whiteAlpha(0.06))
                    .frame(width: width * frac, height: 12)
            }
        }
    }

    private func bubble(_ width: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: Theme.bubbleRadius)
            .fill(whiteAlpha(0.07))
            .frame(width: width, height: 42)
            .frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func chip(_ width: CGFloat) -> some View {
        HStack(spacing: 8) {
            RoundedRectangle(cornerRadius: 5)
                .fill(whiteAlpha(0.07))
                .frame(width: 18, height: 18)
            RoundedRectangle(cornerRadius: 4)
                .fill(whiteAlpha(0.05))
                .frame(height: 10)
        }
        .padding(.horizontal, 8)
        .frame(width: width, height: 30)
        .background(whiteAlpha(0.03), in: RoundedRectangle(cornerRadius: 9))
    }
}

/// Harness brand mark (pickers.rs harness_brand_icon) — the desktop's actual
/// SVG marks, rendered via BrandMarkShape. Claude keeps its brand orange even
/// on the mono surface; others stay neutral (icons.rs convention).
struct HarnessBadge: View {
    let harness: String
    var size: CGFloat = 14
    var dimmed = false
    /// Color for marks that carry no brand color of their own (codex, pi).
    /// Claude keeps its orange regardless.
    var neutral: Color = Theme.text

    var body: some View {
        if let mark = BrandMark.forHarness(harness) {
            BrandMarkShape(mark: mark)
                .fill(
                    (BrandMark.brandTint(for: harness) ?? neutral).opacity(dimmed ? 0.6 : 0.9),
                    style: FillStyle(eoFill: mark.evenOddFill)
                )
                .frame(width: size, height: size)
        } else {
            Color.clear.frame(width: size, height: size)
        }
    }
}
