// 3-zone tablet & foldable shell for non-compact tiers (`.portraitOverlay`,
// `.twoColumn`, `.threeColumn`). Replaces `NavigationSplitView` so iPhone Duo
// unfolded portrait/landscape and iPad render desktop-parity zones as floating
// iOS Liquid Glass rounded cards without mechanical divider walls.
//
// Performance design:
// - Opening or closing a docked panel holds the pre-transition center canvas
//   width (`DockedCanvasWidthHold`) through the entire slide so frame 0 never
//   triggers synchronous TextKit / `LazyVStack` reflow, horizontal jumps,
//   mid-slide `TranscriptView` width-reflow scrolling, or Duo safe-area
//   bleed, then snaps once to the resting width after the slide clears
//   (`dockedNarrowDelay` / `dockedWidenDelay`). Only the GPU `.offset(x:)`
//   transform animates via `IsolatedHorizontalSlide` (zero custom
//   `GeometryEffect` display-link ticks).
// - Both the left sidebar and right detail panel stay persistently mounted and
//   slide off-edge via CoreAnimation-backed GPU transforms (culling opacity
//   once settled) so toggling panels never tears down or rebuilds sidebar
//   lists or `BotBoard`'s `UINavigationController`.
// - Full-height side panels render as lightweight elevated rounded cards
//   (pre-baked 1x `SidebarAmbientBackdrop` + frost wash on the left, clean
//   elevated surface on the right, hairline rim, and analytic shape shadow)
//   with zero full-panel real-time Liquid Glass blur/refraction shaders;
//   Liquid Glass stays reserved for compact interactive controls.

import SwiftUI
#if canImport(UIKit)
    import UIKit
#endif

/// Per-zone observable gate owned by `TabletShellView` so hidden panels and
/// active panel slides pause decorative 30fps `TimelineView` spinners directly
/// at the leaf spinner views without invalidating `TabletShellView.body` or
/// propagating `EnvironmentValues` diffs through the canvas and side panels on
/// frame 0.
@MainActor
@Observable
final class PanelSpinnerPauseGate {
    @ObservationIgnored private var _isSliding = false
    @ObservationIgnored private var _isZoneHidden = false
    /// Single observed flag so leaf spinners only re-evaluate when the
    /// effective paused state actually flips.
    private(set) var isPaused = false

    var isSliding: Bool {
        get { _isSliding }
        set {
            guard _isSliding != newValue else { return }
            _isSliding = newValue
            syncPaused()
        }
    }

    var isZoneHidden: Bool {
        get { _isZoneHidden }
        set {
            guard _isZoneHidden != newValue else { return }
            _isZoneHidden = newValue
            syncPaused()
        }
    }

    private func syncPaused() {
        let next = _isSliding || _isZoneHidden
        if isPaused != next {
            isPaused = next
        }
    }
}

/// Coordinates per-zone `PanelSpinnerPauseGate` instances (canvas, left
/// sidebar, right detail panel) and the active-slide pause timer so panel
/// toggles pause spinners synchronously before frame 0 with zero environment
/// diffs across zone subtrees.
@MainActor
final class PanelSpinnerPauseCoordinator {
    let canvas = PanelSpinnerPauseGate()
    let left = PanelSpinnerPauseGate()
    let right = PanelSpinnerPauseGate()
    var animationsEnabled = false

    private var slidePauseTask: Task<Void, Never>?

    func beginSlide(duration: Duration = TabletGlassPanelStyle.panelSettleDelay) {
        guard animationsEnabled else { return }
        slidePauseTask?.cancel()
        canvas.isSliding = true
        left.isSliding = true
        right.isSliding = true
        slidePauseTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: duration)
            guard !Task.isCancelled, let self else { return }
            self.endSlide()
        }
    }

    func endSlide() {
        slidePauseTask?.cancel()
        slidePauseTask = nil
        canvas.isSliding = false
        left.isSliding = false
        right.isSliding = false
    }

    func setLeftHidden(_ hidden: Bool) {
        left.isZoneHidden = hidden
    }

    func setRightHidden(_ hidden: Bool) {
        right.isZoneHidden = hidden
    }
}

/// Direction of a panel transition, selecting the tuned open spring vs close
/// cubic-bezier timing curve.
enum PanelSlideDirection: Equatable, Sendable {
    case opening
    case closing

    var animation: Animation {
        switch self {
        case .opening: TabletGlassPanelStyle.panelOpenAnimation
        case .closing: TabletGlassPanelStyle.panelCloseAnimation
        }
    }
}

/// Per-layer curve selection so panels, scrim, and docked center canvas stay
/// in exact lockstep across single toggles and `.twoColumn` panel swaps.
struct TabletShellSlideDirections: Equatable, Sendable {
    let canvas: PanelSlideDirection
    let left: PanelSlideDirection
    let right: PanelSlideDirection
    let scrim: PanelSlideDirection

    static func resolve(
        metrics: TabletShellLayoutMetrics,
        isCanvasWidening: Bool,
        leftWasDrawer: Bool
    ) -> TabletShellSlideDirections {
        let canvas: PanelSlideDirection = isCanvasWidening ? .closing : .opening
        let left: PanelSlideDirection
        if metrics.isLeftVisible {
            // In `.twoColumn`, closing the right panel auto-restores the docked
            // left sidebar while the canvas widens; match the closing curve so
            // all three layers move in lockstep.
            left = (metrics.isLeftDocked && isCanvasWidening) ? .closing : .opening
        } else {
            // In `.twoColumn`, opening the right panel auto-tucks the docked
            // left sidebar while the canvas narrows; match the opening curve so
            // the retreating sidebar never collides with the gliding canvas.
            let isAutoTuck = metrics.isRightDocked && !leftWasDrawer && !isCanvasWidening
            left = isAutoTuck ? .opening : .closing
        }
        let right: PanelSlideDirection = metrics.isRightVisible ? .opening : .closing
        let scrim: PanelSlideDirection = metrics.showsScrim ? .opening : .closing
        return TabletShellSlideDirections(canvas: canvas, left: left, right: right, scrim: scrim)
    }
}

/// Holds the pre-transition canvas width on frame 0 and throughout a docked
/// panel close (widening) or open (narrowing) slide so the center canvas never
/// jumps horizontally, clips into iPhone Duo's trailing 84pt Vertical Bar safe
/// area, or triggers mid-slide TextKit/`LazyVStack` reflow and `TranscriptView`
/// width-reflow scrolling, then releases to the resting width and center shift
/// in one non-animated pass once `dockedWidenDelay` / `dockedNarrowDelay`
/// elapses.
@MainActor
@Observable
final class DockedCanvasWidthHold {
    enum Direction: Equatable, Sendable {
        case widening
        case narrowing
    }

    struct Resolution: Equatable, Sendable {
        let width: CGFloat
        let centerShift: CGFloat
        let animateOffset: Bool
        let isWideningSlide: Bool
        let holdDirection: Direction?
    }

    private struct ActiveHold {
        let direction: Direction
        let heldWidth: CGFloat
        let heldOriginMinX: CGFloat
        let containerWidth: CGFloat
        let targetWidth: CGFloat
    }

    /// Incremented only when the deferred hold-release timer expires,
    /// invalidating `TabletShellView.body` without ever mutating observable
    /// state during view evaluation.
    private(set) var releaseGeneration = 0

    @ObservationIgnored private var committedContainerWidth: CGFloat = 0
    @ObservationIgnored private var committedTargetWidth: CGFloat = 0
    @ObservationIgnored private var committedTargetMinX: CGFloat = 0
    @ObservationIgnored private var activeHold: ActiveHold?
    @ObservationIgnored private var releasedAtGeneration: Int?
    @ObservationIgnored private var releaseTask: Task<Void, Never>?

    var hasActiveHold: Bool { activeHold != nil }
    var activeDirection: Direction? { activeHold?.direction }

    /// Horizontal offset from the shell container's center for a canvas frame
    /// starting at `minX` with width `width`.
    static func centerShift(minX: CGFloat, width: CGFloat, containerWidth: CGFloat) -> CGFloat {
        (minX + width / 2) - containerWidth / 2
    }

    /// Computes the horizontal center shift for a wider canvas held through a
    /// docked narrowing slide (`heldWidth > targetWidth`).
    ///
    /// Keeps the held frame strictly inside `[0, maxSafeX]` (preserving Duo's
    /// 1pt clearance from the 84pt Vertical Bar safe area when active) while
    /// fully covering `[targetMinX, targetMinX + targetWidth]` and shifting
    /// `previousMinX` by the minimum distance required so the leading/trailing
    /// anchor never jumps on frame 0 or bounces when the hold releases.
    static func narrowingHeldCenterShift(
        heldWidth: CGFloat,
        previousMinX: CGFloat,
        targetMinX: CGFloat,
        targetWidth: CGFloat,
        containerWidth: CGFloat,
        hasVerticalRail: Bool
    ) -> CGFloat {
        let maxSafeX = max(0, containerWidth - (hasVerticalRail ? 1 : 0))
        let clampedWidth = min(heldWidth, maxSafeX)
        let targetMaxX = targetMinX + targetWidth
        let lower = max(0, targetMaxX - clampedWidth)
        let upper = min(targetMinX, maxSafeX - clampedWidth)
        let heldMinX = min(max(previousMinX, lower), max(lower, upper))
        return centerShift(minX: heldMinX, width: heldWidth, containerWidth: containerWidth)
    }

    /// Pure read safe to call inside `View.body` on frame 0 before `.onChange`
    /// commits. Never mutates observable properties.
    func resolve(
        targetWidth: CGFloat,
        targetMinX: CGFloat,
        containerWidth: CGFloat,
        hasVerticalRail: Bool = false,
        animateLayout: Bool,
        reduceMotion: Bool
    ) -> Resolution {
        _ = releaseGeneration
        let targetShift = Self.centerShift(minX: targetMinX, width: targetWidth, containerWidth: containerWidth)
        guard animateLayout, !reduceMotion, targetWidth > 0, containerWidth > 0 else {
            return Resolution(
                width: targetWidth,
                centerShift: targetShift,
                animateOffset: true,
                isWideningSlide: false,
                holdDirection: nil)
        }

        // Keep holding across body passes while a docked slide is in flight
        // (including if a second docked panel toggles in the same direction
        // before the first timer fires).
        if let hold = activeHold, abs(containerWidth - hold.containerWidth) <= 0.5 {
            switch hold.direction {
            case .widening:
                if targetWidth > hold.heldWidth + 0.5, targetWidth >= hold.targetWidth - 0.5 {
                    return Resolution(
                        width: hold.heldWidth,
                        centerShift: targetShift,
                        animateOffset: true,
                        isWideningSlide: true,
                        holdDirection: .widening)
                }
                if targetWidth < hold.heldWidth - 0.5 {
                    let shift = Self.narrowingHeldCenterShift(
                        heldWidth: hold.heldWidth,
                        previousMinX: hold.heldOriginMinX,
                        targetMinX: targetMinX,
                        targetWidth: targetWidth,
                        containerWidth: containerWidth,
                        hasVerticalRail: hasVerticalRail)
                    return Resolution(
                        width: hold.heldWidth,
                        centerShift: shift,
                        animateOffset: true,
                        isWideningSlide: false,
                        holdDirection: .narrowing)
                }
                return Resolution(
                    width: targetWidth,
                    centerShift: targetShift,
                    animateOffset: true,
                    isWideningSlide: false,
                    holdDirection: nil)

            case .narrowing:
                if targetWidth < hold.heldWidth - 0.5, targetWidth <= hold.targetWidth + 0.5 {
                    let shift = Self.narrowingHeldCenterShift(
                        heldWidth: hold.heldWidth,
                        previousMinX: hold.heldOriginMinX,
                        targetMinX: targetMinX,
                        targetWidth: targetWidth,
                        containerWidth: containerWidth,
                        hasVerticalRail: hasVerticalRail)
                    return Resolution(
                        width: hold.heldWidth,
                        centerShift: shift,
                        animateOffset: true,
                        isWideningSlide: false,
                        holdDirection: .narrowing)
                }
                if targetWidth > hold.heldWidth + 0.5 {
                    return Resolution(
                        width: hold.heldWidth,
                        centerShift: targetShift,
                        animateOffset: true,
                        isWideningSlide: true,
                        holdDirection: .widening)
                }
                return Resolution(
                    width: targetWidth,
                    centerShift: targetShift,
                    animateOffset: true,
                    isWideningSlide: targetWidth > hold.targetWidth + 0.5,
                    holdDirection: nil)
            }
        }

        // Frame 0 of a newly initiated docked open/close, before `.onChange` runs.
        if let direction = Self.holdDirection(
            previousTargetWidth: committedTargetWidth,
            nextTargetWidth: targetWidth,
            previousContainerWidth: committedContainerWidth,
            nextContainerWidth: containerWidth,
            animateLayout: animateLayout,
            reduceMotion: reduceMotion)
        {
            switch direction {
            case .widening:
                return Resolution(
                    width: committedTargetWidth,
                    centerShift: targetShift,
                    animateOffset: true,
                    isWideningSlide: true,
                    holdDirection: .widening)
            case .narrowing:
                let shift = Self.narrowingHeldCenterShift(
                    heldWidth: committedTargetWidth,
                    previousMinX: committedTargetMinX,
                    targetMinX: targetMinX,
                    targetWidth: targetWidth,
                    containerWidth: containerWidth,
                    hasVerticalRail: hasVerticalRail)
                return Resolution(
                    width: committedTargetWidth,
                    centerShift: shift,
                    animateOffset: true,
                    isWideningSlide: false,
                    holdDirection: .narrowing)
            }
        }

        // On the exact render pass triggered when a hold releases, snap both
        // width and centerShift atomically without animating `offsetX` so the
        // anchored edge never bounces.
        let matchesCommitted =
            abs(targetWidth - committedTargetWidth) <= 0.5
            && abs(targetMinX - committedTargetMinX) <= 0.5
            && abs(containerWidth - committedContainerWidth) <= 0.5
        let isJustReleased = matchesCommitted && releasedAtGeneration == releaseGeneration
        return Resolution(
            width: targetWidth,
            centerShift: targetShift,
            animateOffset: !isJustReleased,
            isWideningSlide: false,
            holdDirection: nil)
    }

    /// Commits geometry updates from `.onChange` after frame 0 and schedules
    /// or cancels the deferred hold-release timer.
    func commit(
        targetWidth: CGFloat,
        targetMinX: CGFloat,
        containerWidth: CGFloat,
        animateLayout: Bool,
        reduceMotion: Bool,
        widenDelay: Duration = TabletGlassPanelStyle.dockedWidenDelay,
        narrowDelay: Duration = TabletGlassPanelStyle.dockedNarrowDelay
    ) {
        if let hold = activeHold {
            let sameContainer = abs(containerWidth - hold.containerWidth) <= 0.5
            let unchangedTarget = abs(targetWidth - hold.targetWidth) <= 0.5
            if !animateLayout || reduceMotion || !sameContainer {
                cancel()
                committedTargetWidth = targetWidth
                committedTargetMinX = targetMinX
                committedContainerWidth = containerWidth
                return
            }
            if unchangedTarget {
                committedTargetWidth = targetWidth
                committedTargetMinX = targetMinX
                committedContainerWidth = containerWidth
                return
            }
            switch hold.direction {
            case .widening:
                if targetWidth > hold.heldWidth + 0.5, targetWidth >= hold.targetWidth - 0.5 {
                    activeHold = ActiveHold(
                        direction: .widening,
                        heldWidth: hold.heldWidth,
                        heldOriginMinX: hold.heldOriginMinX,
                        containerWidth: containerWidth,
                        targetWidth: targetWidth)
                    releasedAtGeneration = nil
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    scheduleRelease(after: widenDelay)
                    return
                } else if targetWidth < hold.heldWidth - 0.5 {
                    activeHold = ActiveHold(
                        direction: .narrowing,
                        heldWidth: hold.heldWidth,
                        heldOriginMinX: hold.heldOriginMinX,
                        containerWidth: containerWidth,
                        targetWidth: targetWidth)
                    releasedAtGeneration = nil
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    scheduleRelease(after: narrowDelay)
                    return
                } else {
                    cancel()
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    return
                }
            case .narrowing:
                if targetWidth < hold.heldWidth - 0.5, targetWidth <= hold.targetWidth + 0.5 {
                    activeHold = ActiveHold(
                        direction: .narrowing,
                        heldWidth: hold.heldWidth,
                        heldOriginMinX: hold.heldOriginMinX,
                        containerWidth: containerWidth,
                        targetWidth: targetWidth)
                    releasedAtGeneration = nil
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    scheduleRelease(after: narrowDelay)
                    return
                } else if targetWidth > hold.heldWidth + 0.5 {
                    activeHold = ActiveHold(
                        direction: .widening,
                        heldWidth: hold.heldWidth,
                        heldOriginMinX: hold.heldOriginMinX,
                        containerWidth: containerWidth,
                        targetWidth: targetWidth)
                    releasedAtGeneration = nil
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    scheduleRelease(after: widenDelay)
                    return
                } else {
                    cancel()
                    committedTargetWidth = targetWidth
                    committedTargetMinX = targetMinX
                    committedContainerWidth = containerWidth
                    return
                }
            }
        }

        if let direction = Self.holdDirection(
            previousTargetWidth: committedTargetWidth,
            nextTargetWidth: targetWidth,
            previousContainerWidth: committedContainerWidth,
            nextContainerWidth: containerWidth,
            animateLayout: animateLayout,
            reduceMotion: reduceMotion)
        {
            activeHold = ActiveHold(
                direction: direction,
                heldWidth: committedTargetWidth,
                heldOriginMinX: committedTargetMinX,
                containerWidth: containerWidth,
                targetWidth: targetWidth)
            releasedAtGeneration = nil
            committedTargetWidth = targetWidth
            committedTargetMinX = targetMinX
            committedContainerWidth = containerWidth
            scheduleRelease(after: direction == .widening ? widenDelay : narrowDelay)
            return
        }

        if abs(targetWidth - committedTargetWidth) > 0.5
            || abs(targetMinX - committedTargetMinX) > 0.5
            || abs(containerWidth - committedContainerWidth) > 0.5
            || !animateLayout
            || reduceMotion
        {
            releasedAtGeneration = nil
        }
        committedTargetWidth = targetWidth
        committedTargetMinX = targetMinX
        committedContainerWidth = containerWidth
    }

    func cancel() {
        releaseTask?.cancel()
        releaseTask = nil
        activeHold = nil
        releasedAtGeneration = nil
    }

    private func scheduleRelease(after delay: Duration) {
        releaseTask?.cancel()
        releaseTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self else { return }
            self.releaseTask = nil
            guard self.activeHold != nil else { return }
            self.activeHold = nil
            self.releaseGeneration &+= 1
            self.releasedAtGeneration = self.releaseGeneration
        }
    }

    static func holdDirection(
        previousTargetWidth: CGFloat,
        nextTargetWidth: CGFloat,
        previousContainerWidth: CGFloat,
        nextContainerWidth: CGFloat,
        animateLayout: Bool,
        reduceMotion: Bool
    ) -> Direction? {
        guard animateLayout, !reduceMotion else { return nil }
        guard previousTargetWidth > 0, previousContainerWidth > 0 else { return nil }
        guard abs(nextContainerWidth - previousContainerWidth) <= 0.5 else { return nil }
        if nextTargetWidth > previousTargetWidth + 0.5 {
            return .widening
        }
        if nextTargetWidth < previousTargetWidth - 0.5 {
            return .narrowing
        }
        return nil
    }

    static func shouldHoldPreviousWidth(
        previousTargetWidth: CGFloat,
        nextTargetWidth: CGFloat,
        previousContainerWidth: CGFloat,
        nextContainerWidth: CGFloat,
        animateLayout: Bool,
        reduceMotion: Bool
    ) -> Bool {
        holdDirection(
            previousTargetWidth: previousTargetWidth,
            nextTargetWidth: nextTargetWidth,
            previousContainerWidth: previousContainerWidth,
            nextContainerWidth: nextContainerWidth,
            animateLayout: animateLayout,
            reduceMotion: reduceMotion) != nil
    }
}

extension EnvironmentValues {
    /// True while a view is hosted inside a floating side panel
    /// (`TabletShellView` left sidebar or right detail card) so child pages
    /// keep their backgrounds transparent instead of painting opaque slabs
    /// over the card surface.
    @Entry var hostedInGlassPanel = false
    /// Pauses decorative micro-spinner `TimelineView` loops while a persistent
    /// panel is tucked offscreen so hidden sidebars burn 0% CPU/GPU.
    @Entry var pauseSpinnerAnimations = false
    /// Active panel-slide spinner pause gate observed strictly by leaf spinner
    /// views (`ProgressRing`, `WorkingSpinner`, `MiniSpinner`, `CypherPulse`).
    @Entry var panelSpinnerPauseGate: PanelSpinnerPauseGate? = nil
}

/// Shared geometry and Liquid Glass styling for floating tablet/Duo side panels.
enum TabletGlassPanelStyle {
    /// Minimum corner radius when hardware bezel concentricity resolves smaller
    /// (e.g. square-cornered external displays or iOS 26 fallback).
    static let minimumCornerRadius: CGFloat = 24
    /// Corner radius for the Right Detail Panel on iPhone Duo, where the right
    /// Vertical Bar sits between the panel and the physical display bezel.
    /// Matches the 48pt vertical rail glass pill's 24pt cap curvature 1:1.
    static let duoRightPanelCornerRadius: CGFloat = 24
    /// Width of the docked Right Detail Panel on iPhone Duo unfolded landscape
    /// (`867pt` usable width), placing its leading edge just past the `475.5pt`
    /// physical hinge crease so chat and detail split evenly across the fold.
    static let duoTwoColumnRightWidth: CGFloat = 380
    /// Outer breathing margin around floating glass cards touching a display bezel.
    static let outerInset: CGFloat = 10
    /// Trailing inset for the Right Detail Panel when iPhone Duo's right
    /// Vertical Bar already reserves `~12pt` before its `48pt` glass rail,
    /// leaving a clean `16pt` breathing channel between panel and rail.
    static let duoRightTrailingInset: CGFloat = 4
    /// Breathing gap between a docked glass card and the center canvas.
    static let canvasGap: CGFloat = 4
    /// Slightly wider gap beside the Duo hinge crease when the right panel opens.
    static let duoRightCanvasGap: CGFloat = 6

    /// Critically damped spring curve for opening panels (zero overshoot; fast
    /// offscreen acceleration followed by a long gentle on-screen deceleration).
    static let panelOpenAnimation: Animation = .smooth(duration: 0.26, extraBounce: 0)
    /// Alias preserved for callers and tests referencing the base open curve.
    static let panelAnimation: Animation = panelOpenAnimation
    /// Symmetric cubic-bezier curve for closing panels, closing scrim, and
    /// closing docked-canvas glides. Starts smoothly from rest instead of a
    /// spring's immediate velocity burst (which whipped panels offscreen in
    /// ~108ms) and completes cleanly at 280ms with no offscreen tail.
    static let panelCloseAnimation: Animation = .timingCurve(0.32, 0.0, 0.28, 1.0, duration: 0.28)
    /// Delay after a docked open starts before narrowing the held wider canvas
    /// to its resting width (clears the 260ms `panelOpenAnimation` spring travel
    /// with a 40ms margin so TextKit reflow and `TranscriptView` width-reflow
    /// scrolling never compete with the slide).
    static let dockedNarrowDelay: Duration = .milliseconds(300)
    /// Delay after a docked close starts before widening the held narrower
    /// canvas to its resting width (clears the 280ms `panelCloseAnimation`
    /// with a 20ms margin so widening never competes with the slide).
    static let dockedWidenDelay: Duration = .milliseconds(300)
    /// Settling margin before culling offscreen panel opacity or releasing
    /// transient right-panel sessions after a `panelOpenAnimation` slide
    /// finishes. Exceeds `.smooth(duration: 0.26, extraBounce: 0)`'s ~500ms
    /// deceleration tail so hidden culling never fires mid-slide.
    static let panelSettleDelay: Duration = .milliseconds(600)

    /// Resolves the Right Detail Panel width for `tier`, aligning to the Duo
    /// physical hinge crease when the vertical bar is active in `.twoColumn`.
    static func rightPanelWidth(for tier: AdaptiveShellTier, hasVerticalRail: Bool) -> CGFloat {
        if tier == .twoColumn, hasVerticalRail {
            return duoTwoColumnRightWidth
        }
        return tier.rightPanelWidth
    }

    /// Resolves the Right Detail Panel corner radius: `24pt` on Duo to harmonize
    /// with the `48pt` vertical rail capsule, or bezel-concentric on iPad.
    static func rightPanelCornerRadius(concentric: CGFloat?, hasVerticalRail: Bool) -> CGFloat? {
        hasVerticalRail ? duoRightPanelCornerRadius : concentric
    }

    /// Resolves trailing outer inset for the Right Detail Panel.
    static func rightPanelTrailingInset(hasVerticalRail: Bool) -> CGFloat {
        hasVerticalRail ? duoRightTrailingInset : outerInset
    }
}

/// Applies lightweight elevated floating-card chrome to a full-height docked or
/// drawer side panel without live full-panel Liquid Glass refraction shaders.
///
/// The drop shadow is cast strictly by the opaque rounded-rect base shape
/// (never the scrollable content subtree), letting CoreAnimation use an
/// analytic shadow path with zero offscreen alpha rasterization while keeping
/// a crisp specular hairline rim and optional pre-baked ambient light wash.
private struct FloatingPanelSurfaceModifier<Ambient: View>: ViewModifier {
    let cornerRadius: CGFloat?
    var suppressInnerHighlight = false
    @ViewBuilder var ambientBackdrop: Ambient
    @Environment(\.colorScheme) private var colorScheme

    private var isDark: Bool { colorScheme == .dark }

    private var baseFill: Color {
        isDark ? grey(0x18) : neutral(0.976)
    }

    private var frostVeil: Color {
        isDark ? grey(0x18).opacity(0.56) : Color.white.opacity(0.48)
    }

    private var sheenGradient: LinearGradient {
        LinearGradient(
            colors: isDark
                ? [Color.white.opacity(0.035), Color.clear]
                : [Color.white.opacity(0.55), Color.clear],
            startPoint: .top,
            endPoint: UnitPoint(x: 0.5, y: 0.32))
    }

    private var rimStroke: LinearGradient {
        LinearGradient(
            colors: isDark
                ? [Color.white.opacity(0.16), Color.white.opacity(0.08), Color.white.opacity(0.05)]
                : [Color.black.opacity(0.075), Color.black.opacity(0.095)],
            startPoint: .top,
            endPoint: .bottom)
    }

    private var innerHighlight: LinearGradient {
        LinearGradient(
            colors: isDark
                ? [Color.white.opacity(0.07), Color.clear]
                : [Color.white.opacity(0.85), Color.clear],
            startPoint: .top,
            endPoint: UnitPoint(x: 0.5, y: 0.14))
    }

    func body(content: Content) -> some View {
        if let cornerRadius {
            let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            styled(content: content, shape: shape)
        } else {
            let shape = ConcentricRectangle(
                corners: .concentric(minimum: .fixed(TabletGlassPanelStyle.minimumCornerRadius)),
                isUniform: true)
            styled(content: content, shape: shape)
        }
    }

    private func styled<S: Shape>(content: Content, shape: S) -> some View {
        let hasAmbient = Ambient.self != EmptyView.self
        return
            content
            .background {
                ZStack {
                    if hasAmbient {
                        ambientBackdrop
                        frostVeil
                    } else {
                        baseFill
                        sheenGradient
                    }
                }
            }
            .overlay {
                if !suppressInnerHighlight {
                    // `stroke` clipped to `shape` keeps the inner half of the
                    // stroke strictly inside the card for both `RoundedRectangle`
                    // and `ConcentricRectangle` (which is `Shape`, not `InsettableShape`).
                    shape
                        .stroke(innerHighlight, lineWidth: 2)
                        .allowsHitTesting(false)
                }
            }
            .overlay {
                shape
                    .stroke(rimStroke, lineWidth: 1)
                    .allowsHitTesting(false)
            }
            .clipShape(shape)
            .background {
                shape
                    .fill(baseFill)
                    .shadow(
                        color: isDark ? Color.black.opacity(0.40) : Color.black.opacity(0.085),
                        radius: 14,
                        x: 0,
                        y: 4)
            }
            .environment(\.hostedInGlassPanel, true)
    }
}

extension FloatingPanelSurfaceModifier where Ambient == EmptyView {
    init(cornerRadius: CGFloat?, suppressInnerHighlight: Bool = false) {
        self.init(
            cornerRadius: cornerRadius,
            suppressInnerHighlight: suppressInnerHighlight,
            ambientBackdrop: { EmptyView() })
    }
}

/// Pure scroll-reactive vertical parallax math for `SidebarAmbientBackdrop`.
/// Uses a seamless dual-tile vertical conveyor instead of oscillating sine
/// waves so the light field ALWAYS moves monotonically in the exact same
/// direction as the center canvas content (drag down → light glides down,
/// drag up → light glides up) and wraps invisibly across arbitrary scroll
/// lengths without ever reversing direction.
struct SidebarAmbientParallax: Equatable, Sendable {
    /// Ratio of ambient light travel to center-canvas scroll distance.
    static let factor: CGFloat = 0.35
    /// Minimum tile height so short containers still yield a spacious gradient.
    static let minimumTileHeight: CGFloat = 720

    /// Height of one seamless repeating tile for a viewport of `viewportHeight`.
    static func tileHeight(for viewportHeight: CGFloat) -> CGFloat {
        guard viewportHeight.isFinite, viewportHeight > 0 else { return minimumTileHeight }
        return max(minimumTileHeight, viewportHeight)
    }

    /// Top-aligned Y offset in `[-tileHeight, 0]` for a 2-tile vertical stack
    /// (`totalHeight = 2 * tileHeight`). Decreasing `scrollY` (finger dragging
    /// down, content moving down) increases screen Y monotonically; increasing
    /// `scrollY` (finger dragging up, content moving up) decreases screen Y
    /// monotonically.
    static func wrappedOffset(scrollY: CGFloat, tileHeight: CGFloat, reduceMotion: Bool) -> CGFloat {
        guard !reduceMotion, scrollY.isFinite, tileHeight.isFinite, tileHeight > 0 else { return 0 }
        let raw = -scrollY * factor
        let rem = raw.truncatingRemainder(dividingBy: tileHeight)
        if rem > 0 {
            return rem - tileHeight
        }
        return rem == 0 ? 0 : rem
    }
}

#if canImport(UIKit)
    /// Pre-bakes one seamless vertically-tileable atmospheric backdrop image at
    /// 1x logical resolution (`~286×720`, ~800 KB) using CoreGraphics gradients
    /// instead of live `MeshGradient`s and six `radius: 32` Gaussian blurs.
    /// Viewed through Liquid Glass refraction, 1x soft gradients are visually
    /// identical while cutting scroll and transition GPU cost dramatically.
    @MainActor
    final class SidebarAmbientTileCache {
        static let shared = SidebarAmbientTileCache()

        struct Key: Hashable {
            let hueTenths: Int?
            let isDark: Bool
            let widthBucket: Int
            let heightBucket: Int
        }

        private var cache: [Key: UIImage] = [:]
        private var order: [Key] = []
        private let maxEntries = 8
        /// Count of rendered tiles (exposed for tests).
        private(set) var renders = 0

        func tile(workspaceHue: Double?, isDark: Bool, width: CGFloat, height: CGFloat) -> UIImage {
            let w = max(64, ceil(width / 8) * 8)
            let h = max(SidebarAmbientParallax.minimumTileHeight, ceil(height / 16) * 16)
            let key = Key(
                hueTenths: workspaceHue.map { Int(($0 * 10).rounded()) },
                isDark: isDark,
                widthBucket: Int(w),
                heightBucket: Int(h))
            if let hit = cache[key] {
                return hit
            }
            renders += 1
            let image = Self.renderTile(workspaceHue: workspaceHue, isDark: isDark, size: CGSize(width: w, height: h))
            cache[key] = image
            order.append(key)
            if order.count > maxEntries {
                let evicted = order.removeFirst()
                cache.removeValue(forKey: evicted)
            }
            return image
        }

        private static func renderTile(workspaceHue: Double?, isDark: Bool, size: CGSize) -> UIImage {
            let isTinted = workspaceHue != nil
            let baseHue = wrapHue(workspaceHue ?? 236)
            let warmHue = wrapHue(baseHue - 30)
            let coolHue = wrapHue(baseHue + 28)
            let bgColor = UIColor(isDark ? grey(0x12) : Color.white)

            let edgeLeft: UIColor
            let edgeMid: UIColor
            let warmPool: UIColor
            let coolPool: UIColor
            let highlightRibbon: UIColor
            let warmEdgeWash: UIColor
            let coolEdgeWash: UIColor

            if isDark {
                let c = isTinted ? 0.078 : 0.024
                edgeLeft = UIColor(oklch(0.24, c * 0.72, baseHue))
                edgeMid = UIColor(oklch(0.19, c * 0.42, baseHue))
                warmEdgeWash = UIColor(oklch(0.31, c * 1.00, warmHue))
                coolEdgeWash = UIColor(oklch(0.29, c * 0.95, coolHue))
                warmPool = UIColor(oklch(0.35, c * 1.05, warmHue).opacity(isTinted ? 0.46 : 0.34))
                coolPool = UIColor(oklch(0.32, c * 1.05, coolHue).opacity(isTinted ? 0.44 : 0.32))
                highlightRibbon = UIColor(oklch(0.48, c * 0.45, baseHue).opacity(isTinted ? 0.22 : 0.18))
            } else {
                let c = isTinted ? 0.056 : 0.020
                edgeLeft = UIColor(oklch(0.89, c * 0.72, baseHue))
                edgeMid = UIColor(oklch(0.95, c * 0.35, baseHue))
                warmEdgeWash = UIColor(oklch(0.84, c * 1.05, warmHue))
                coolEdgeWash = UIColor(oklch(0.85, c * 1.00, coolHue))
                warmPool = UIColor(oklch(0.81, c * 1.15, warmHue).opacity(isTinted ? 0.50 : 0.40))
                coolPool = UIColor(oklch(0.82, c * 1.10, coolHue).opacity(isTinted ? 0.48 : 0.38))
                highlightRibbon = UIColor(Color.white.opacity(0.78))
            }

            let format = UIGraphicsImageRendererFormat()
            format.scale = 1.0
            format.opaque = true

            return UIGraphicsImageRenderer(size: size, format: format).image { rendererContext in
                let ctx = rendererContext.cgContext
                let w = size.width
                let h = size.height
                let space = CGColorSpaceCreateDeviceRGB()

                // 1. Base horizontal field — uniform across y=0 and y=1 so tile joins are invisible.
                bgColor.setFill()
                ctx.fill(CGRect(origin: .zero, size: size))
                if let baseGrad = CGGradient(
                    colorsSpace: space,
                    colors: [edgeLeft.cgColor, edgeMid.cgColor, bgColor.cgColor] as CFArray,
                    locations: [0.0, 0.52, 1.0])
                {
                    ctx.drawLinearGradient(
                        baseGrad,
                        start: CGPoint(x: 0, y: 0),
                        end: CGPoint(x: w, y: 0),
                        options: [])
                }

                // 2. Soft leading-edge vertical tonal variation (warm upper third, cool lower third),
                //    fading completely to clear before y=0 and y=1 so vertical tiling is seamless.
                drawSoftEllipse(
                    in: ctx, space: space, color: warmEdgeWash.withAlphaComponent(0.72),
                    center: CGPoint(x: w * 0.06, y: h * 0.33),
                    rx: w * 0.58, ry: h * 0.27, angleDegrees: 0)
                drawSoftEllipse(
                    in: ctx, space: space, color: coolEdgeWash.withAlphaComponent(0.72),
                    center: CGPoint(x: w * 0.06, y: h * 0.67),
                    rx: w * 0.58, ry: h * 0.27, angleDegrees: 0)

                // 3. Silk-like angled light pools tucked strictly inside the tile interior
                //    (radial falloff reaches 0 before y=0 and y=1) for smooth glass-rim parallax.
                drawSoftEllipse(
                    in: ctx, space: space, color: warmPool,
                    center: CGPoint(x: w * 0.44, y: h * 0.28),
                    rx: w * 0.64, ry: h * 0.21, angleDegrees: -14)
                drawSoftEllipse(
                    in: ctx, space: space, color: highlightRibbon,
                    center: CGPoint(x: w * 0.50, y: h * 0.50),
                    rx: w * 0.54, ry: h * 0.14, angleDegrees: -18)
                drawSoftEllipse(
                    in: ctx, space: space, color: coolPool,
                    center: CGPoint(x: w * 0.46, y: h * 0.72),
                    rx: w * 0.62, ry: h * 0.21, angleDegrees: 16)

                // 4. Clean trailing feather back into `Theme.bg` before the canvas gap.
                if let edgeGrad = CGGradient(
                    colorsSpace: space,
                    colors: [bgColor.withAlphaComponent(0).cgColor, bgColor.cgColor] as CFArray,
                    locations: [0.0, 1.0])
                {
                    ctx.drawLinearGradient(
                        edgeGrad,
                        start: CGPoint(x: w * 0.72, y: 0),
                        end: CGPoint(x: w, y: 0),
                        options: [])
                }
            }
        }

        private static func drawSoftEllipse(
            in ctx: CGContext,
            space: CGColorSpace,
            color: UIColor,
            center: CGPoint,
            rx: CGFloat,
            ry: CGFloat,
            angleDegrees: CGFloat
        ) {
            guard rx > 0, ry > 0 else { return }
            let clear = color.withAlphaComponent(0).cgColor
            let mid = color.withAlphaComponent(color.cgColor.alpha * 0.45).cgColor
            guard
                let gradient = CGGradient(
                    colorsSpace: space,
                    colors: [color.cgColor, mid, clear] as CFArray,
                    locations: [0.0, 0.52, 1.0])
            else { return }
            ctx.saveGState()
            ctx.translateBy(x: center.x, y: center.y)
            ctx.rotate(by: angleDegrees * .pi / 180)
            ctx.scaleBy(x: rx, y: ry)
            ctx.drawRadialGradient(
                gradient,
                startCenter: .zero, startRadius: 0,
                endCenter: .zero, endRadius: 1,
                options: [])
            ctx.restoreGState()
        }

        private static func wrapHue(_ degrees: Double) -> Double {
            let mod = degrees.truncatingRemainder(dividingBy: 360)
            return mod < 0 ? mod + 360 : mod
        }
    }
#endif

/// Restrained atmospheric light field rendered strictly behind the docked left
/// sidebar so native `.glassEffect(.regular)` refracts real tonal depth and
/// specular edge highlights while fading completely to `Theme.bg` before the
/// center chat canvas begins. Uses a pre-baked static bitmap tile and isolates
/// scroll observation to a tiny translation-only leaf view.
private struct SidebarAmbientBackdrop: View {
    let workspaceHue: Double?
    let width: CGFloat
    let ambientScroll: CanvasScrollAmbientModel

    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        GeometryReader { proxy in
            let tileHeight = SidebarAmbientParallax.tileHeight(for: proxy.size.height)
            #if canImport(UIKit)
                let tile = SidebarAmbientTileCache.shared.tile(
                    workspaceHue: workspaceHue,
                    isDark: colorScheme == .dark,
                    width: max(width, proxy.size.width),
                    height: tileHeight)
                ParallaxBitmapConveyor(
                    tile: tile,
                    viewportSize: proxy.size,
                    tileHeight: tileHeight,
                    ambientScroll: ambientScroll)
            #else
                Theme.bg
            #endif
        }
        .frame(width: max(0, width))
        .frame(maxHeight: .infinity)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

#if canImport(UIKit)
    /// Tiny scroll-observing leaf view: reads `ambientScroll.scrollY` and shifts
    /// two pre-baked static bitmap tiles via GPU `.offset(y:)` without rebuilding
    /// palettes, meshes, or blurs on scroll.
    private struct ParallaxBitmapConveyor: View {
        let tile: UIImage
        let viewportSize: CGSize
        let tileHeight: CGFloat
        let ambientScroll: CanvasScrollAmbientModel

        @Environment(\.accessibilityReduceMotion) private var reduceMotion

        var body: some View {
            let yOffset = SidebarAmbientParallax.wrappedOffset(
                scrollY: ambientScroll.scrollY,
                tileHeight: tileHeight,
                reduceMotion: reduceMotion)

            VStack(spacing: 0) {
                Image(uiImage: tile)
                    .resizable()
                    .interpolation(.low)
                    .frame(width: viewportSize.width, height: tileHeight)
                Image(uiImage: tile)
                    .resizable()
                    .interpolation(.low)
                    .frame(width: viewportSize.width, height: tileHeight)
            }
            .offset(y: yOffset)
            .frame(width: viewportSize.width, height: viewportSize.height, alignment: .top)
            .clipped()
        }
    }
#endif

/// CoreAnimation-backed horizontal slide wrapper that isolates `animation`
/// strictly to `.offset(x:)`.
///
/// Using `.transaction(value: offsetX)` strips the panel slide animation ONLY
/// on the transaction where `offsetX` changes — so child width snaps, lists,
/// and TextKit layout stay single-pass without animated reflow while unrelated
/// inner animations (e.g. sidebar collapse, transcript scroll, composer morph)
/// pass through completely untouched. Unlike a custom `GeometryEffect`,
/// SwiftUI's native `.offset(x:)` does not invoke user Swift code on every
/// display-link frame.
private struct IsolatedHorizontalSlide<Content: View>: View {
    let offsetX: CGFloat
    let animation: Animation?
    @ViewBuilder var content: Content

    var body: some View {
        content
            .transaction(value: offsetX) { transaction in
                transaction.animation = nil
            }
            .geometryGroup()
            .offset(x: offsetX)
            .animation(animation, value: offsetX)
    }
}

/// Leading toolbar button on tablet tiers that toggles the left sidebar
/// (collapses/restores when docked; opens/closes the slide-over drawer when
/// hidden or auto-tucked).
struct SidebarToggleButton: View {
    let shell: TabletShellController

    var body: some View {
        Button {
            shell.toggleLeftSidebar()
        } label: {
            Image(systemName: "sidebar.leading")
        }
        .accessibilityLabel(shell.isLeftSidebarVisible ? "Hide Sidebar" : "Show Sidebar")
        .accessibilityIdentifier("sidebar-toggle")
    }
}

/// Hosts the Left Sidebar, Center Main Canvas, and Right Detail Panel according
/// to `AdaptiveShellState`.
struct TabletShellView<
    SidebarHeader: View,
    SidebarContent: View,
    Canvas: View,
    RightPanel: View
>: View {
    let shell: TabletShellController
    /// Live width-derived tier from the parent `GeometryReader` so frame 1
    /// renders the exact tier without waiting for an `onChange` pass.
    let liveTier: AdaptiveShellTier
    /// Session inspector host observed locally here (never in `HomeView`) so
    /// opening/closing the right panel does not invalidate `HomeView.body`.
    let inspector: DetailInspector
    /// Extra occlusion clearance beyond `safeAreaInsets` (iOS 27.1+ Duo Vertical
    /// Bar / camera cutout). Always `.zero` on standard iPhone and iPad.
    var occlusionInsets: OcclusionInsets = .zero
    /// Optional OKLCH hue (degrees) for the subtle atmospheric backdrop behind
    /// the docked left sidebar (matches the active Workspace's colour, or nil
    /// for a neutral studio mist in Sessions mode).
    var sidebarAmbientHue: Double? = nil
    @ViewBuilder var sidebarHeader: SidebarHeader
    @ViewBuilder var sidebarContent: SidebarContent
    @ViewBuilder var canvas: Canvas
    @ViewBuilder var rightPanel:
        (_ target: RightDetailTarget?, _ inspectorContent: AnyView?, _ warmShell: Bool) -> RightPanel

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.duoVerticalRail) private var duoVerticalRail
    /// Suppresses panel slide animations on the initial mount pass so cold launch
    /// (including deep links and `-sheet` launch specs) settles directly into
    /// its target column layout instead of sliding panels out/in on frame 1.
    @State private var animateLayout = false
    /// Bezel-concentric corner radius measured from the window's physical
    /// display corners at `TabletGlassPanelStyle.outerInset`, shared by both
    /// Left Sidebar and Right Detail Panel so their corners match harmoniously.
    @State private var concentricPanelRadius: CGFloat?
    /// Tracks whether the hidden left sidebar has finished sliding offscreen so
    /// we can drop its opacity to 0 (letting CoreAnimation cull the offscreen
    /// panel completely when resting hidden without tearing down the view).
    @State private var leftHiddenSettled = false
    @State private var leftSettleTask: Task<Void, Never>?
    /// Tracks whether the persistent right detail panel has finished sliding
    /// offscreen so we can drop its opacity to 0 and release transient live
    /// sessions while keeping lightweight `BotBoard` navigation warm.
    @State private var rightHiddenSettled = true
    @State private var rightVisuallyOpen = false
    @State private var rightShellWarmed = false
    @State private var mountedRightKey: RightPanelContentKey = .none
    @State private var rightRevealTask: Task<Void, Never>?
    @State private var cachedRightTarget: RightDetailTarget?
    @State private var cachedRightInspector: AnyView?
    /// Remembers whether each side panel was last presented as a drawer so the
    /// very first frame of a drawer dismissal stays above the fading scrim
    /// before `.onChange` runs.
    @State private var leftWasDrawer = false
    @State private var rightWasDrawer = false
    @State private var rightSettleTask: Task<Void, Never>?
    /// Per-zone spinner pause gates (canvas, left sidebar, right panel) paused
    /// synchronously before frame 0 on panel toggles without propagating
    /// `EnvironmentValues` diffs into child trees.
    @State private var spinnerCoordinator = PanelSpinnerPauseCoordinator()
    /// Constant observable interactivity gate for the persistent right panel
    /// so open/close toggles update only leaf shortcut and session-tracking
    /// modifiers instead of broadcasting an environment diff on frame 0.
    @State private var rightPanelInteractivityGate = RightPanelInteractivityGate(isInteractive: false)
    /// Holds the pre-transition canvas width during docked open/close slides
    /// so frame 0 never jumps, clips into Duo's rail, or triggers mid-slide reflow.
    @State private var canvasWidthHold = DockedCanvasWidthHold()

    private enum RightPanelContentKey: Equatable {
        case none
        case target(RightDetailTarget)
        case inspector
    }

    private struct RightPreMountTrigger: Equatable {
        let needsPreMount: Bool
        let key: RightPanelContentKey
    }

    private struct CanvasGeometryKey: Equatable {
        let targetWidth: CGFloat
        let targetMinX: CGFloat
        let containerWidth: CGFloat
        let animateLayout: Bool
        let reduceMotion: Bool
    }

    private func animation(for direction: PanelSlideDirection) -> Animation? {
        animateLayout && !reduceMotion ? direction.animation : nil
    }

    var body: some View {
        let layout = shell.effectiveState(for: liveTier)
        let activeTarget = shell.rightDetailTarget
        let activeInspector = inspector.content
        let hasRightPanelContent = activeTarget != nil || activeInspector != nil
        let activeRightKey: RightPanelContentKey =
            if let activeTarget {
                .target(activeTarget)
            } else if activeInspector != nil {
                .inspector
            } else {
                .none
            }
        let needsOffscreenPreMount =
            animateLayout
            && !reduceMotion
            && layout.rightPresentation != .hidden
            && hasRightPanelContent
            && !rightVisuallyOpen
            && (activeRightKey != mountedRightKey || rightHiddenSettled)
        let visualLayout: AdaptiveShellState = {
            guard needsOffscreenPreMount else { return layout }
            var staged = layout
            staged.setRightPanelOpen(false)
            return staged
        }()
        let preMountTrigger = RightPreMountTrigger(
            needsPreMount: needsOffscreenPreMount,
            key: activeRightKey)
        let hasVerticalRail = duoVerticalRail.isActive
        let inset = TabletGlassPanelStyle.outerInset

        GeometryReader { proxy in
            let metrics = TabletShellLayoutMetrics.resolve(
                containerSize: proxy.size,
                layout: visualLayout,
                hasRightPanelContent: hasRightPanelContent && !needsOffscreenPreMount,
                hasVerticalRail: hasVerticalRail,
                leadingOcclusion: occlusionInsets.leading)
            let leftAboveScrim = metrics.isLeftDrawer || (!metrics.isLeftVisible && leftWasDrawer)
            let rightAboveScrim = metrics.isRightDrawer || (!metrics.isRightVisible && rightWasDrawer)
            let effectiveRightPresentation: ShellPanelPresentation =
                metrics.isRightDrawer ? .drawer : (metrics.isRightVisible ? .docked : .hidden)
            let showActiveRightContent = metrics.isRightVisible || needsOffscreenPreMount
            let displayedRightTarget = showActiveRightContent ? activeTarget : cachedRightTarget
            let displayedRightInspector = showActiveRightContent ? activeInspector : cachedRightInspector

            let railClearance = metrics.railClearance(hasVerticalRail: hasVerticalRail)
            let targetCanvasFrameWidth = max(0, metrics.canvasWidth - railClearance)
            let targetCanvasMinX = metrics.canvasOffsetX
            let canvasResolution = canvasWidthHold.resolve(
                targetWidth: targetCanvasFrameWidth,
                targetMinX: targetCanvasMinX,
                containerWidth: metrics.containerWidth,
                hasVerticalRail: hasVerticalRail,
                animateLayout: animateLayout,
                reduceMotion: reduceMotion)
            let canvasFrameWidth = canvasResolution.width
            let canvasSlideOffset = canvasResolution.centerShift
            let slideDirections = TabletShellSlideDirections.resolve(
                metrics: metrics,
                isCanvasWidening: canvasResolution.isWideningSlide,
                leftWasDrawer: leftWasDrawer)
            let canvasAnimation =
                canvasResolution.animateOffset ? animation(for: slideDirections.canvas) : nil
            let canvasGeometryKey = CanvasGeometryKey(
                targetWidth: targetCanvasFrameWidth,
                targetMinX: targetCanvasMinX,
                containerWidth: metrics.containerWidth,
                animateLayout: animateLayout,
                reduceMotion: reduceMotion)

            ZStack(alignment: .topLeading) {
                // Layer 0: Center canvas. Both opening (narrowing) and closing
                // (widening) a docked panel hold the pre-transition canvas
                // width through the slide and snap once after
                // `dockedNarrowDelay` / `dockedWidenDelay` so the canvas stays
                // strictly inside `containerWidth` (and clear of Duo's right
                // Vertical Bar) with zero mid-slide TextKit/`LazyVStack` reflow.
                IsolatedHorizontalSlide(
                    offsetX: canvasSlideOffset,
                    animation: canvasAnimation
                ) {
                    canvas
                        .frame(width: canvasFrameWidth, height: metrics.containerHeight)
                        .clipped()
                        .ignoresSafeArea(.container, edges: .horizontal)
                        .frame(width: metrics.containerWidth, height: metrics.containerHeight, alignment: .top)
                }
                .frame(width: metrics.containerWidth, height: metrics.containerHeight, alignment: .topLeading)
                .clipped()
                .environment(\.panelSpinnerPauseGate, spinnerCoordinator.canvas)
                .zIndex(0)

                // Layer 2: Scrim behind open drawers (pure GPU opacity fade).
                Theme.adaptive(light: Color.black.opacity(0.14), dark: Color.black.opacity(0.28))
                    .ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture {
                        shell.dismissDrawers()
                    }
                    .allowsHitTesting(metrics.showsScrim)
                    .accessibilityLabel("Dismiss panel")
                    .accessibilityAddTraits(.isButton)
                    .accessibilityIdentifier("shell-scrim")
                    .accessibilityHidden(!metrics.showsScrim)
                    .opacity(metrics.showsScrim ? 1 : 0)
                    .animation(animation(for: slideDirections.scrim), value: metrics.showsScrim)
                    .zIndex(2)

                // Layer 1 (docked) or 3 (drawer): Single persistent Left Sidebar.
                // Never destroyed/recreated on toggle; glides via GPU transform only.
                IsolatedHorizontalSlide(
                    offsetX: metrics.leftOffsetX,
                    animation: animation(for: slideDirections.left)
                ) {
                    leftSidebar(width: metrics.leftWidth)
                        .padding(.top, inset)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(edges: .bottom)
                        .ignoresSafeArea(.container, edges: .horizontal)
                        .allowsHitTesting(metrics.isLeftVisible)
                        .accessibilityHidden(!metrics.isLeftVisible)
                        .environment(\.panelSpinnerPauseGate, spinnerCoordinator.left)
                        .opacity(leftHiddenSettled && !metrics.isLeftVisible ? 0 : 1)
                }
                .zIndex(leftAboveScrim ? 3 : 1)

                // Layer 1 (docked) or 3 (drawer): Persistent Right Detail Panel.
                // Keeps its container and warm `BotBoard` `NavigationStack`
                // structurally mounted offscreen without `if/else` swaps so
                // cold first open and transient reopens pre-mount offscreen
                // before sliding in smoothly from offscreen.
                ZStack(alignment: .trailing) {
                    Color.clear
                        .allowsHitTesting(false)
                    IsolatedHorizontalSlide(
                        offsetX: metrics.rightOffsetX,
                        animation: animation(for: slideDirections.right)
                    ) {
                        rightPanelContainer(
                            width: metrics.rightWidth,
                            hasVerticalRail: hasVerticalRail,
                            target: displayedRightTarget,
                            inspectorContent: displayedRightInspector,
                            warmShell: rightShellWarmed
                        )
                        .padding(.top, inset)
                        .padding(.trailing, metrics.rightTrailingInset)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(.container, edges: .horizontal)
                        .allowsHitTesting(metrics.isRightVisible)
                        .accessibilityHidden(!metrics.isRightVisible)
                        .environment(\.rightPanelInteractivityGate, rightPanelInteractivityGate)
                        .environment(\.panelSpinnerPauseGate, spinnerCoordinator.right)
                        .opacity(rightHiddenSettled && !metrics.isRightVisible && !needsOffscreenPreMount ? 0 : 1)
                    }
                }
                .frame(width: metrics.containerWidth, alignment: .trailing)
                .frame(maxHeight: .infinity)
                .clipped()
                .ignoresSafeArea(edges: .bottom)
                .zIndex(rightAboveScrim ? 3 : 1)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .onChange(of: canvasGeometryKey, initial: true) { _, next in
                canvasWidthHold.commit(
                    targetWidth: next.targetWidth,
                    targetMinX: next.targetMinX,
                    containerWidth: next.containerWidth,
                    animateLayout: next.animateLayout,
                    reduceMotion: next.reduceMotion)
            }
            .onChange(of: visualLayout.leftPresentation, initial: true) { old, next in
                handleLeftPresentationChange(from: old, to: next)
            }
            .onChange(of: effectiveRightPresentation, initial: true) { old, next in
                handleRightPresentationChange(from: old, to: next)
            }
            .onChange(of: preMountTrigger, initial: true) { _, trigger in
                handleRightPreMountTrigger(trigger)
            }
            .onChange(of: activeTarget, initial: true) { _, next in
                if let next {
                    cachedRightTarget = next
                    cachedRightInspector = nil
                }
            }
            .onChange(of: inspector.content != nil, initial: true) { _, hasInspector in
                if hasInspector {
                    cachedRightInspector = inspector.content
                    if shell.rightDetailTarget == nil {
                        cachedRightTarget = nil
                    }
                }
            }
        }
        .padding(.top, occlusionInsets.top)
        .padding(.leading, occlusionInsets.leading)
        .padding(.bottom, occlusionInsets.bottom)
        .padding(.trailing, occlusionInsets.trailing)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.bg.ignoresSafeArea())
        // Shell chrome already cleared outer occlusions so children do not double-pad.
        .environment(\.duoOcclusionInsets, .zero)
        .background {
            concentricRadiusProbe
        }
        .onAppear {
            wirePreTransitionPauseHook()
        }
        .onChange(of: reduceMotion, initial: true) { _, next in
            spinnerCoordinator.animationsEnabled = animateLayout && !next
        }
        .task {
            await Task.yield()
            animateLayout = true
            spinnerCoordinator.animationsEnabled = !reduceMotion
            // Warm up the offscreen right-panel `NavigationStack` once launch
            // settles so the very first right-panel open never pays the
            // 103-145ms `UINavigationController` cold-mount stall on frame 0.
            try? await Task.sleep(for: .milliseconds(250))
            guard !Task.isCancelled else { return }
            rightShellWarmed = true
        }
        .onDisappear {
            shell.onWillChangePanelPresentation = nil
            leftSettleTask?.cancel()
            rightSettleTask?.cancel()
            rightRevealTask?.cancel()
            rightPanelInteractivityGate.isInteractive = false
            spinnerCoordinator.endSlide()
            canvasWidthHold.cancel()
        }
    }

    private func wirePreTransitionPauseHook() {
        let coordinator = spinnerCoordinator
        let interactivityGate = rightPanelInteractivityGate
        shell.onWillChangePanelPresentation = { [weak coordinator, weak interactivityGate] _, next in
            guard let coordinator else { return }
            coordinator.beginSlide()
            coordinator.setLeftHidden(next.leftPresentation == .hidden)
            if next.rightPresentation == .hidden {
                coordinator.setRightHidden(true)
                interactivityGate?.isInteractive = false
            }
        }
    }

    private func handleRightPreMountTrigger(_ trigger: RightPreMountTrigger) {
        rightRevealTask?.cancel()
        rightRevealTask = nil
        guard trigger.needsPreMount else {
            if trigger.key != .none, rightVisuallyOpen || !animateLayout || reduceMotion {
                mountedRightKey = trigger.key
            }
            return
        }
        rightSettleTask?.cancel()
        let key = trigger.key
        rightRevealTask = Task { @MainActor in
            // Commit the newly mounted right-panel subtree in its own
            // offscreen CoreAnimation transaction before starting the slide.
            await withCheckedContinuation { continuation in
                DispatchQueue.main.async {
                    continuation.resume()
                }
            }
            guard !Task.isCancelled else { return }
            rightRevealTask = nil
            rightHiddenSettled = false
            mountedRightKey = key
        }
    }

    private func handleLeftPresentationChange(
        from old: ShellPanelPresentation, to next: ShellPanelPresentation
    ) {
        spinnerCoordinator.setLeftHidden(next == .hidden)
        if old != next {
            spinnerCoordinator.beginSlide()
        }
        leftSettleTask?.cancel()
        if next != .hidden {
            leftHiddenSettled = false
            leftWasDrawer = (next == .drawer)
            return
        }
        if !animateLayout || reduceMotion {
            leftHiddenSettled = true
            leftWasDrawer = false
            return
        }
        leftWasDrawer = (old == .drawer)
        leftSettleTask = Task { @MainActor in
            try? await Task.sleep(for: TabletGlassPanelStyle.panelSettleDelay)
            guard !Task.isCancelled else { return }
            leftHiddenSettled = true
            leftWasDrawer = false
        }
    }

    private func handleRightPresentationChange(
        from old: ShellPanelPresentation, to next: ShellPanelPresentation
    ) {
        spinnerCoordinator.setRightHidden(next == .hidden)
        rightPanelInteractivityGate.isInteractive = (next != .hidden)
        if old != next {
            spinnerCoordinator.beginSlide()
        }
        rightSettleTask?.cancel()
        if next != .hidden {
            rightHiddenSettled = false
            rightVisuallyOpen = true
            rightWasDrawer = (next == .drawer)
            cachedRightTarget = shell.rightDetailTarget
            cachedRightInspector = shell.rightDetailTarget == nil ? inspector.content : nil
            if let target = cachedRightTarget {
                mountedRightKey = .target(target)
            } else if cachedRightInspector != nil {
                mountedRightKey = .inspector
            }
            return
        }
        rightVisuallyOpen = false
        if !animateLayout || reduceMotion {
            rightHiddenSettled = true
            rightWasDrawer = false
            releaseTransientRightContentIfNeeded()
            return
        }
        rightWasDrawer = (old == .drawer)
        rightSettleTask = Task { @MainActor in
            try? await Task.sleep(for: TabletGlassPanelStyle.panelSettleDelay)
            guard !Task.isCancelled else { return }
            rightHiddenSettled = true
            rightWasDrawer = false
            releaseTransientRightContentIfNeeded()
        }
    }

    /// Releases live sessions, read-only threads, search views, and session
    /// inspectors once the closing right panel has settled hidden (so
    /// `sessionOffScreen` / store cleanup runs), while keeping lightweight
    /// `.botPage` `BotBoard` instances warm for zero-lag reopen.
    private func releaseTransientRightContentIfNeeded() {
        cachedRightInspector = nil
        if mountedRightKey == .inspector {
            mountedRightKey = .none
        }
        if let target = cachedRightTarget {
            if case .botPage = target {
                // Keep warm NavigationStack and board page.
            } else {
                cachedRightTarget = nil
                if mountedRightKey == .target(target) {
                    mountedRightKey = .none
                }
            }
        }
    }

    @ViewBuilder
    private var concentricRadiusProbe: some View {
        if #available(iOS 27.0, *) {
            GeometryReader { proxy in
                let inset = TabletGlassPanelStyle.outerInset
                let radius = Self.resolvedConcentricRadius(proxy: proxy, inset: inset)
                Color.clear
                    .onChange(of: radius, initial: true) { _, next in
                        concentricPanelRadius = next
                    }
            }
            .ignoresSafeArea()
            .allowsHitTesting(false)
        }
    }

    @available(iOS 27.0, *)
    private static func resolvedConcentricRadius(proxy: GeometryProxy, inset: CGFloat) -> CGFloat? {
        let size = proxy.size
        guard size.width > inset * 2, size.height > inset * 2 else { return nil }
        let frame = CGRect(
            x: inset,
            y: inset,
            width: size.width - inset * 2,
            height: size.height - inset * 2)
        guard let radii = proxy.concentricCornerRadii(in: frame) else { return nil }
        let dominant = max(
            radii.topLeading,
            max(radii.bottomLeading, max(radii.topTrailing, radii.bottomTrailing)))
        return max(TabletGlassPanelStyle.minimumCornerRadius, dominant)
    }

    private func leftSidebar(width: CGFloat) -> some View {
        VStack(spacing: 0) {
            sidebarHeader
            sidebarContent
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .modifier(
            FloatingPanelSurfaceModifier(cornerRadius: concentricPanelRadius) {
                SidebarAmbientBackdrop(
                    workspaceHue: sidebarAmbientHue,
                    width: width,
                    ambientScroll: shell.ambientScroll)
            })
    }

    private func rightPanelContainer(
        width: CGFloat,
        hasVerticalRail: Bool,
        target: RightDetailTarget?,
        inspectorContent: AnyView?,
        warmShell: Bool
    ) -> some View {
        let radius = TabletGlassPanelStyle.rightPanelCornerRadius(
            concentric: concentricPanelRadius,
            hasVerticalRail: hasVerticalRail
        )
        return rightPanel(target, inspectorContent, warmShell)
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .modifier(
                FloatingPanelSurfaceModifier(
                    cornerRadius: radius,
                    suppressInnerHighlight: target?.isArtifact == true))
    }
}

/// Native Liquid Glass vertical rail overlay rendered inside iPhone Duo's
/// system vertical bar strip (directly below the clock and signal ring).
/// Mounted at window-full-bleed scope in `HomeView` so it sits inside the
/// trailing/leading vertical bar safe area cleanly across all tablet tiers.
struct DuoVerticalRailOverlay<Footer: View>: View {
    let shell: TabletShellController
    let metrics: DuoVerticalRailMetrics
    let host: DuoVerticalRailHost
    var onQuickNewSession: (() -> Void)? = nil
    @ViewBuilder var footer: Footer

    var body: some View {
        let pillWidth: CGFloat = 48
        let edgeOffset = max(4, metrics.centerFromEdge - pillWidth / 2)
        let isLeading = metrics.edge == .leading

        ZStack(alignment: isLeading ? .topLeading : .topTrailing) {
            Color.clear
                .allowsHitTesting(false)

            GlassEffectContainer(spacing: 12) {
                VStack(spacing: 12) {
                    if let primary = host.primaryContent {
                        VStack(spacing: 4) {
                            primary
                        }
                        .padding(.vertical, 5)
                        .padding(.horizontal, 4)
                        .frame(width: pillWidth)
                        .glassEffect(.regular.interactive(), in: Capsule())
                    }

                    DuoVerticalRailSidebarButton(shell: shell)

                    if let onQuickNewSession {
                        Button(action: onQuickNewSession) {
                            Image(systemName: "square.and.pencil")
                                .font(.system(size: 16.5, weight: .medium))
                                .foregroundStyle(Theme.text)
                                .frame(width: 46, height: 46)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .glassEffect(.regular.interactive(), in: Circle())
                        .accessibilityLabel("New Session")
                        .accessibilityIdentifier("duo-rail-new-session")
                    }

                    Spacer(minLength: 12)

                    footer
                }
                .frame(maxHeight: .infinity)
            }
            .padding(.top, metrics.contentTopY)
            .padding(.bottom, 24)
            .padding(isLeading ? .leading : .trailing, edgeOffset)
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("duo-vertical-rail")
        }
    }
}

/// Leaf button so toggling the left sidebar only re-renders this single circle
/// instead of the entire `DuoVerticalRailOverlay` `GlassEffectContainer`.
private struct DuoVerticalRailSidebarButton: View {
    let shell: TabletShellController

    var body: some View {
        let sidebarVisible = shell.isLeftSidebarVisible
        Button {
            shell.toggleLeftSidebar()
        } label: {
            Image(systemName: "sidebar.leading")
                .font(.system(size: 16.5, weight: .medium))
                .foregroundStyle(sidebarVisible ? Theme.text : Theme.textMuted)
                .frame(width: 46, height: 46)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .glassEffect(.regular.interactive(), in: Circle())
        .accessibilityLabel(sidebarVisible ? "Hide Sidebar" : "Show Sidebar")
        .accessibilityAddTraits(sidebarVisible ? .isSelected : [])
        .accessibilityIdentifier("sidebar-toggle")
    }
}
