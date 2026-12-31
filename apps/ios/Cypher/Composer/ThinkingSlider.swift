// iOS 26 Liquid Glass draggable stepped Thinking slider, matching the desktop's
// `crates/ui/src/pickers/slider.rs::render_thinking_slider`: neutral monochrome
// rail, filled progress segment, discrete stop dots below the track, a resting
// capsule thumb that springs into a Liquid Glass lens when pressed/dragged,
// tap-to-jump + scrub-to-snap with selection haptics, and clickable tick labels.

import SwiftUI
import UIKit

/// Pure step/fraction geometry shared with unit tests (exact port of
/// `crates/ui/src/pickers/slider.rs`).
enum ThinkingSliderMath {
    /// Snaps an X coordinate against horizontal track `[left, left + width]`
    /// to the nearest step index in `0..<count`.
    static func stepIndex(x: CGFloat, left: CGFloat, width: CGFloat, count: Int) -> Int {
        guard count > 1, x.isFinite, left.isFinite, width.isFinite, width > 0 else { return 0 }
        let ratio = min(max((x - left) / width, 0), 1)
        let raw = (ratio * CGFloat(count - 1)).rounded()
        return min(max(Int(raw), 0), count - 1)
    }

    /// Normalized track position in `0...1` for step `index` out of `count`.
    static func fraction(index: Int, count: Int) -> CGFloat {
        guard count > 1 else { return 0.5 }
        let clamped = min(max(index, 0), count - 1)
        return CGFloat(clamped) / CGFloat(count - 1)
    }
}

struct ThinkingSliderView: View {
    let levels: [String]
    let selectedLevel: String
    let onSelect: (String) -> Void

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var isPressed = false
    @State private var dragPreview: String?
    @State private var lastHapticIndex: Int?

    // Geometry constants (scaled from desktop `slider.rs` for iOS touch).
    private let trackHeight: CGFloat = 32
    private let railHeight: CGFloat = 5
    private let dotDrop: CGFloat = 9
    private let dotSize: CGFloat = 2.5
    private let restWidth: CGFloat = 26
    private let restHeight: CGFloat = 16
    private let heldWidth: CGFloat = 40
    private let heldHeight: CGFloat = 26
    private let lensZoom: CGFloat = 1.45

    private var displayedLevel: String {
        if let dragPreview, levels.contains(dragPreview) { return dragPreview }
        if levels.contains(selectedLevel) { return selectedLevel }
        return levels.first ?? selectedLevel
    }

    private var activeIndex: Int {
        levels.firstIndex(of: displayedLevel) ?? 0
    }

    private var fraction: CGFloat {
        ThinkingSliderMath.fraction(index: activeIndex, count: levels.count)
    }

    private var compactTicks: Bool { levels.count >= 5 }

    private var railColor: Color {
        Theme.adaptive(light: .black.opacity(0.10), dark: .white.opacity(0.12))
    }

    private var fillColor: Color {
        Theme.adaptive(light: .black.opacity(0.42), dark: .white.opacity(0.55))
    }

    private var dotColor: Color {
        Theme.adaptive(light: .black.opacity(0.28), dark: .white.opacity(0.32))
    }

    private var restingThumbColor: Color {
        colorScheme == .dark ? neutral(0.92) : .white
    }

    private var thumbSpring: Animation? {
        reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.72)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            headerRow
            sliderTrack
            tickLabelsRow
        }
    }

    private var headerRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text("Thinking")
                .font(Theme.sans(12, weight: .medium))
                .foregroundStyle(Theme.textMuted)
            Spacer(minLength: 8)
            Text(HarnessCatalog.reasoningLabel(displayedLevel))
                .font(Theme.sans(12, weight: .medium))
                .foregroundStyle(Theme.text)
                .lineLimit(1)
                .accessibilityIdentifier("model-thinking-value")
        }
    }

    private var sliderTrack: some View {
        GeometryReader { geo in
            let horizontalInset = restWidth / 2
            let railWidth = max(1, geo.size.width - horizontalInset * 2)
            let midY = trackHeight / 2
            let thumbCenterX = horizontalInset + fraction * railWidth

            ZStack(alignment: .topLeading) {
                // Base neutral monochrome rail.
                Capsule()
                    .fill(railColor)
                    .frame(width: railWidth, height: railHeight)
                    .offset(x: horizontalInset, y: midY - railHeight / 2)

                // Filled neutral progress segment (never system blue).
                Capsule()
                    .fill(fillColor)
                    .frame(width: max(railHeight, fraction * railWidth), height: railHeight)
                    .offset(x: horizontalInset, y: midY - railHeight / 2)

                // Discrete stop dots below the rail.
                ForEach(0..<levels.count, id: \.self) { ix in
                    let stopFrac = ThinkingSliderMath.fraction(index: ix, count: levels.count)
                    let stopX = horizontalInset + stopFrac * railWidth
                    Circle()
                        .fill(dotColor)
                        .frame(width: dotSize, height: dotSize)
                        .offset(x: stopX - dotSize / 2, y: midY + dotDrop - dotSize / 2)
                }

                // Thumb: resting crisp capsule → swollen iOS 26 Liquid Glass lens.
                let slideAnim: Animation? =
                    reduceMotion ? nil : .interactiveSpring(response: 0.22, dampingFraction: 0.86)
                thumbView(railWidth: railWidth)
                    .position(x: thumbCenterX, y: midY)
                    .animation(thumbSpring, value: isPressed)
                    .animation(slideAnim, value: activeIndex)
            }
            .frame(width: geo.size.width, height: trackHeight)
            .contentShape(Rectangle())
            .gesture(
                DragGesture(minimumDistance: 0, coordinateSpace: .local)
                    .onChanged { value in
                        let idx = ThinkingSliderMath.stepIndex(
                            x: value.location.x,
                            left: horizontalInset,
                            width: railWidth,
                            count: levels.count)
                        if !isPressed {
                            isPressed = true
                            lastHapticIndex = activeIndex
                        }
                        guard levels.indices.contains(idx) else { return }
                        let level = levels[idx]
                        if dragPreview != level {
                            dragPreview = level
                        }
                        if lastHapticIndex != idx {
                            lastHapticIndex = idx
                            UISelectionFeedbackGenerator().selectionChanged()
                        }
                    }
                    .onEnded { value in
                        let idx = ThinkingSliderMath.stepIndex(
                            x: value.location.x,
                            left: horizontalInset,
                            width: railWidth,
                            count: levels.count)
                        let picked = levels.indices.contains(idx) ? levels[idx] : dragPreview
                        isPressed = false
                        dragPreview = nil
                        lastHapticIndex = nil
                        if let picked, picked != selectedLevel {
                            onSelect(picked)
                        }
                    }
            )
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("Thinking level")
            .accessibilityValue(HarnessCatalog.reasoningLabel(displayedLevel))
            .accessibilityIdentifier("model-thinking-track")
            .accessibilityAdjustableAction { direction in
                switch direction {
                case .increment:
                    let next = min(activeIndex + 1, levels.count - 1)
                    if levels.indices.contains(next), levels[next] != selectedLevel {
                        UISelectionFeedbackGenerator().selectionChanged()
                        onSelect(levels[next])
                    }
                case .decrement:
                    let prev = max(activeIndex - 1, 0)
                    if levels.indices.contains(prev), levels[prev] != selectedLevel {
                        UISelectionFeedbackGenerator().selectionChanged()
                        onSelect(levels[prev])
                    }
                @unknown default:
                    break
                }
            }
        }
        .frame(height: trackHeight)
    }

    @ViewBuilder
    private func thumbView(railWidth: CGFloat) -> some View {
        let width = isPressed ? heldWidth : restWidth
        let height = isPressed ? heldHeight : restHeight
        let isDark = colorScheme == .dark

        ZStack {
            if isPressed {
                // Magnified rail + filled segment + stop dots refracted inside the lens.
                magnifiedLensContents(width: width, height: height, railWidth: railWidth)
                    .clipShape(Capsule())
                    .opacity(0.95)
            }

            Capsule()
                .fill(
                    isPressed
                        ? Theme.sheetPanel.opacity(isDark ? 0.28 : 0.36)
                        : restingThumbColor)

            if isPressed {
                Capsule()
                    .fill(
                        LinearGradient(
                            colors: [.white.opacity(isDark ? 0.24 : 0.48), .clear],
                            startPoint: .top,
                            endPoint: .center))
            }
        }
        .frame(width: width, height: height)
        .modifier(LiquidGlassThumbChrome(isPressed: isPressed, isDark: isDark))
    }

    private func magnifiedLensContents(width: CGFloat, height: CGFloat, railWidth: CGFloat) -> some View {
        let center = fraction * railWidth
        let zoomedRailH = railHeight * lensZoom
        let zoomedDotSize = dotSize * lensZoom
        let zoomedDotY = height / 2 + dotDrop * lensZoom
        let toLens: (CGFloat) -> CGFloat = { x in (x - center) * lensZoom + width / 2 }

        return ZStack(alignment: .topLeading) {
            // Magnified base rail.
            Capsule()
                .fill(railColor)
                .frame(width: railWidth * lensZoom, height: zoomedRailH)
                .offset(x: toLens(0), y: height / 2 - zoomedRailH / 2)

            // Magnified fill.
            Capsule()
                .fill(fillColor)
                .frame(width: max(zoomedRailH, center * lensZoom), height: zoomedRailH)
                .offset(x: toLens(0), y: height / 2 - zoomedRailH / 2)

            // Magnified stop dots.
            ForEach(0..<levels.count, id: \.self) { ix in
                let x = toLens(ThinkingSliderMath.fraction(index: ix, count: levels.count) * railWidth)
                Circle()
                    .fill(dotColor)
                    .frame(width: zoomedDotSize, height: zoomedDotSize)
                    .offset(x: x - zoomedDotSize / 2, y: zoomedDotY - zoomedDotSize / 2)
            }
        }
        .frame(width: width, height: height)
    }

    private var tickLabelsRow: some View {
        HStack(spacing: 0) {
            if levels.count == 1, let only = levels.first {
                Spacer(minLength: 0)
                tickButton(only, alignment: .center)
                Spacer(minLength: 0)
            } else {
                ForEach(Array(levels.enumerated()), id: \.element) { ix, level in
                    if ix > 0 {
                        Spacer(minLength: 2)
                    }
                    let alignment: Alignment =
                        ix == 0 ? .leading : (ix == levels.count - 1 ? .trailing : .center)
                    tickButton(level, alignment: alignment)
                }
            }
        }
        .padding(.horizontal, 2)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("thinking-levels")
    }

    private func tickButton(_ level: String, alignment: Alignment) -> some View {
        let selected = level == displayedLevel
        let text = HarnessCatalog.reasoningTickLabel(level, compact: compactTicks)
        return Button {
            guard level != selectedLevel else { return }
            UISelectionFeedbackGenerator().selectionChanged()
            onSelect(level)
        } label: {
            Text(text)
                .font(Theme.sans(11, weight: selected ? .medium : .regular))
                .foregroundStyle(selected ? Theme.text : Theme.textMuted.opacity(0.65))
                .lineLimit(1)
                .minimumScaleFactor(0.8)
                .frame(minWidth: 26, minHeight: 26, alignment: alignment)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(HarnessCatalog.reasoningLabel(level))
        .accessibilityIdentifier("thinking-\(level)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Applies native iOS 26 Liquid Glass refraction while held, transitioning cleanly
/// to a crisp solid capsule with contact shadow at rest.
private struct LiquidGlassThumbChrome: ViewModifier {
    let isPressed: Bool
    let isDark: Bool

    func body(content: Content) -> some View {
        if isPressed {
            content
                .glassEffect(.regular, in: Capsule())
                .overlay(
                    Capsule()
                        .strokeBorder(
                            Color.white.opacity(isDark ? 0.36 : 0.85),
                            lineWidth: 0.85)
                )
                .shadow(color: .black.opacity(0.18), radius: 8, x: 0, y: 3)
        } else {
            content
                .overlay(
                    Capsule()
                        .strokeBorder(
                            Theme.adaptive(light: .black.opacity(0.12), dark: .white.opacity(0.18)),
                            lineWidth: 0.5)
                )
                .shadow(color: .black.opacity(0.22), radius: 1.5, x: 0, y: 0.5)
                .shadow(color: .black.opacity(0.10), radius: 4, x: 0, y: 1)
        }
    }
}
