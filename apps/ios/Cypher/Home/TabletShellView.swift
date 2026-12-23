// 3-zone tablet & foldable shell for non-compact tiers (`.portraitOverlay`,
// `.twoColumn`, `.threeColumn`). Replaces `NavigationSplitView` so iPhone Duo
// unfolded portrait/landscape and iPad render desktop-parity zones as floating
// iOS Liquid Glass rounded cards without mechanical divider walls.
//
// Performance design:
// - The center canvas snaps directly to its resting width in one layout pass
//   and glides horizontally via a scoped GPU-only `.offset(x:)` transform, so
//   opening/closing left or right panels never triggers per-frame TextKit
//   relayout storms across 20 intermediate widths.
// - The left sidebar stays mounted in one view identity across docked, drawer,
//   and hidden states (sliding off-edge via GPU transform and culling once
//   settled hidden) so toggling panels never tears down or rebuilds sidebar
//   lists or loses scroll/collapse state.
// - `SidebarAmbientBackdrop` pre-bakes its soft atmospheric light field once
//   into a 1x cached bitmap per `(hue, colorScheme, size)` and translates two
//   cached image tiles on scroll (zero live MeshGradients or Gaussian blurs).

import SwiftUI
#if canImport(UIKit)
    import UIKit
#endif

extension EnvironmentValues {
    /// True while a view is hosted inside a floating Liquid Glass side panel
    /// (`TabletShellView` left sidebar or right detail card) so child pages
    /// keep their backgrounds transparent instead of painting opaque slabs
    /// over the glass.
    @Entry var hostedInGlassPanel = false
    /// Pauses decorative micro-spinner `TimelineView` loops while a persistent
    /// panel is tucked offscreen so hidden sidebars burn 0% CPU/GPU.
    @Entry var pauseSpinnerAnimations = false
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

    /// Critically damped spring curve scoped strictly to GPU panel slide
    /// transforms and scrim fade (zero overshoot so sliding panels never cross
    /// into horizontal safe areas or vibrate at rest).
    static let panelAnimation: Animation = .smooth(duration: 0.26, extraBounce: 0)
    /// Settling margin before culling offscreen panel glass/backdrop after a
    /// `panelAnimation` slide finishes.
    static let panelSettleDelay: Duration = .milliseconds(360)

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

/// Applies native iOS Liquid Glass rounded-card chrome to a docked or drawer
/// side panel. Relies on `.glassEffect(.regular)`'s native hardware elevation
/// shadow instead of a post-glass SwiftUI `.shadow(radius:)` modifier (which
/// forces CoreAnimation to rasterize the alpha channel of the entire panel
/// subtree on every animation frame).
private struct FloatingGlassPanelModifier: ViewModifier {
    let cornerRadius: CGFloat?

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
        content
            .clipShape(shape)
            .glassEffect(.regular, in: shape)
            .environment(\.hostedInGlassPanel, true)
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

/// Scoped GPU horizontal translation `GeometryEffect`.
///
/// SwiftUI's built-in `.offset(x:)` does not interpolate inside the closure-based
/// `.animation(_:body:)` modifier when state changes without `withAnimation`, causing
/// panels to snap instantaneously. A `GeometryEffect` with `animatableData` smoothly
/// interpolates strictly inside `.animation(_:body:)` while preserving hit-testing and
/// global coordinate frames and leaving `.frame(width:)` un-animated (single layout pass).
struct HorizontalSlideEffect: GeometryEffect {
    var x: CGFloat

    var animatableData: CGFloat {
        get { x }
        set { x = newValue }
    }

    func effectValue(size: CGSize) -> ProjectionTransform {
        ProjectionTransform(CGAffineTransform(translationX: x, y: 0))
    }
}

/// Scoped GPU horizontal glide `GeometryEffect` for the center canvas.
///
/// Keeps the underlying `NavigationStack` / UIKit view rooted at its exact
/// resting slot `[dockedLeft .. containerWidth - dockedRight - railClearance]`
/// (`ProjectionTransform.identity` at rest, exact hit-testing, and `maxX`
/// strictly `< containerWidth` throughout `openLeft` so UIKit never transiently
/// attaches/detaches Duo's 84pt trailing Vertical Bar safe area) while smoothly
/// interpolating `animatedCenter` inside `.animation(_:body:)` from the prior
/// visual center to `targetCenter` without any frame-0 snap or blank gap.
struct CanvasCenterGlideEffect: GeometryEffect {
    var animatedCenter: CGFloat
    let targetCenter: CGFloat

    var animatableData: CGFloat {
        get { animatedCenter }
        set { animatedCenter = newValue }
    }

    var visualDelta: CGFloat { animatedCenter - targetCenter }

    func effectValue(size: CGSize) -> ProjectionTransform {
        ProjectionTransform(CGAffineTransform(translationX: visualDelta, y: 0))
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
    @ViewBuilder var rightPanel: (_ target: RightDetailTarget?, _ inspectorContent: AnyView?) -> RightPanel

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
    /// we can drop its opacity to 0 (letting CoreAnimation cull the glass
    /// backdrop completely when resting hidden without tearing down the view).
    @State private var leftHiddenSettled = false
    @State private var leftSettleTask: Task<Void, Never>?
    /// Remembers whether each side panel was last presented as a drawer so the
    /// very first frame of a drawer dismissal stays above the fading scrim (and
    /// keeps the docked backdrop off) before `.onChange` runs.
    @State private var leftWasDrawer = false
    @State private var rightWasDrawer = false
    @State private var rightSettleTask: Task<Void, Never>?

    private var panelAnimation: Animation? {
        animateLayout && !reduceMotion ? TabletGlassPanelStyle.panelAnimation : nil
    }

    var body: some View {
        let layout = shell.effectiveState(for: liveTier)
        let activeTarget = shell.rightDetailTarget
        let activeInspector = inspector.content
        let hasRightPanelContent = activeTarget != nil || activeInspector != nil
        let hasVerticalRail = duoVerticalRail.isActive
        let inset = TabletGlassPanelStyle.outerInset

        GeometryReader { proxy in
            let metrics = TabletShellLayoutMetrics.resolve(
                containerSize: proxy.size,
                layout: layout,
                hasRightPanelContent: hasRightPanelContent,
                hasVerticalRail: hasVerticalRail,
                leadingOcclusion: occlusionInsets.leading)
            let leftAboveScrim = metrics.isLeftDrawer || (!metrics.isLeftVisible && leftWasDrawer)
            let rightAboveScrim = metrics.isRightDrawer || (!metrics.isRightVisible && rightWasDrawer)
            let effectiveRightPresentation: ShellPanelPresentation =
                metrics.isRightDrawer ? .drawer : (metrics.isRightVisible ? .docked : .hidden)

            ZStack(alignment: .topLeading) {
                // Layer 0: Center canvas. Width snaps ONCE per panel toggle (zero
                // per-frame TextKit reflow); centered in the shell container and
                // translated by `canvasCenterShift` so its resting frame stays at
                // `[dockedLeft .. containerWidth - dockedRight]` while clipping
                // strictly inside the shell bounds (never bleeding into Duo's rail).
                // The outer shell already cleared horizontal safe areas and Duo
                // occlusions, so `.ignoresSafeArea(edges: .horizontal)` prevents
                // UIKit scroll views from double-applying horizontal safe-area
                // insets during a horizontal slide transform.
                // Layer 0: Center canvas. Width and resting slot snap ONCE per
                // panel toggle (zero per-frame TextKit reflow) while
                // `CanvasCenterGlideEffect` (`GeometryEffect`) smoothly glides
                // the canvas from its prior visual center to `delta == 0` at
                // rest. Leaving `railClearance` (`1pt`) on Duo when the right
                // panel is closed keeps `maxX < containerWidth` throughout
                // `openLeft` so `UINavigationController` never triggers a
                // 2-pass `567 -> 483 -> 567` safe-area width bounce at settle.
                let railClearance: CGFloat = (hasVerticalRail && !metrics.isRightVisible) ? 1 : 0
                canvas
                    .frame(
                        width: max(0, metrics.canvasWidth - railClearance),
                        height: metrics.containerHeight
                    )
                    .clipped()
                    .padding(.leading, metrics.canvasOffsetX)
                    .animation(panelAnimation) {
                        $0.modifier(
                            CanvasCenterGlideEffect(
                                animatedCenter: metrics.canvasCenterShift,
                                targetCenter: metrics.canvasCenterShift))
                    }
                    .frame(width: metrics.containerWidth, height: metrics.containerHeight, alignment: .topLeading)
                    .clipped()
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
                    .animation(panelAnimation) { $0.opacity(metrics.showsScrim ? 1 : 0) }
                    .zIndex(2)

                // Layer 1 (docked) or 3 (drawer): Single persistent Left Sidebar.
                // Never destroyed/recreated on toggle; glides via GPU transform only.
                let showsBackdrop =
                    metrics.isLeftDocked
                    || (!metrics.isLeftVisible && !leftHiddenSettled && !leftWasDrawer)
                leftSidebar(width: metrics.leftWidth, showsBackdrop: showsBackdrop)
                    .padding(.top, inset)
                    .padding(.bottom, inset)
                    .ignoresSafeArea(edges: .bottom)
                    .allowsHitTesting(metrics.isLeftVisible)
                    .accessibilityHidden(!metrics.isLeftVisible)
                    .environment(\.pauseSpinnerAnimations, !metrics.isLeftVisible)
                    .opacity(leftHiddenSettled && !metrics.isLeftVisible ? 0 : 1)
                    .animation(panelAnimation) { $0.modifier(HorizontalSlideEffect(x: metrics.leftOffsetX)) }
                    .zIndex(leftAboveScrim ? 3 : 1)

                // Layer 1 (docked) or 3 (drawer): Right Detail Panel.
                // Scoped pure `.move(edge: .trailing)` GPU slide (no `.scale` or
                // offscreen group `.opacity` over Liquid Glass).
                ZStack(alignment: .trailing) {
                    Color.clear
                        .allowsHitTesting(false)
                    if metrics.isRightVisible {
                        rightPanelContainer(
                            width: metrics.rightWidth,
                            hasVerticalRail: hasVerticalRail,
                            target: activeTarget,
                            inspectorContent: activeInspector
                        )
                        .padding(.top, inset)
                        .padding(.trailing, metrics.rightTrailingInset)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(edges: .bottom)
                        .transition(.move(edge: .trailing))
                    }
                }
                .frame(width: metrics.containerWidth, height: metrics.containerHeight, alignment: .trailing)
                .clipped()
                .animation(panelAnimation, value: metrics.isRightVisible)
                .zIndex(rightAboveScrim ? 3 : 1)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .onChange(of: layout.leftPresentation, initial: true) { old, next in
                handleLeftPresentationChange(from: old, to: next)
            }
            .onChange(of: effectiveRightPresentation, initial: true) { old, next in
                handleRightPresentationChange(from: old, to: next)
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
        .task {
            await Task.yield()
            animateLayout = true
        }
        .onDisappear {
            leftSettleTask?.cancel()
            rightSettleTask?.cancel()
        }
    }

    private func handleLeftPresentationChange(
        from old: ShellPanelPresentation, to next: ShellPanelPresentation
    ) {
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
        rightSettleTask?.cancel()
        if next != .hidden {
            rightWasDrawer = (next == .drawer)
            return
        }
        guard old == .drawer, animateLayout, !reduceMotion else {
            rightWasDrawer = false
            return
        }
        rightWasDrawer = true
        rightSettleTask = Task { @MainActor in
            try? await Task.sleep(for: TabletGlassPanelStyle.panelSettleDelay)
            guard !Task.isCancelled else { return }
            rightWasDrawer = false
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

    private func leftSidebar(width: CGFloat, showsBackdrop: Bool) -> some View {
        ZStack {
            if showsBackdrop {
                clippedAmbientBackdrop(width: width, cornerRadius: concentricPanelRadius)
            }
            VStack(spacing: 0) {
                sidebarHeader
                sidebarContent
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .modifier(FloatingGlassPanelModifier(cornerRadius: concentricPanelRadius))
        }
        .frame(width: width)
        .frame(maxHeight: .infinity)
    }

    @ViewBuilder
    private func clippedAmbientBackdrop(width: CGFloat, cornerRadius: CGFloat?) -> some View {
        let backdrop = SidebarAmbientBackdrop(
            workspaceHue: sidebarAmbientHue,
            width: width,
            ambientScroll: shell.ambientScroll
        )
        .padding(0.5)

        if let cornerRadius {
            backdrop.clipShape(
                RoundedRectangle(cornerRadius: max(0, cornerRadius - 0.5), style: .continuous)
            )
        } else {
            backdrop.clipShape(
                ConcentricRectangle(
                    corners: .concentric(minimum: .fixed(TabletGlassPanelStyle.minimumCornerRadius)),
                    isUniform: true)
            )
        }
    }

    private func rightPanelContainer(
        width: CGFloat,
        hasVerticalRail: Bool,
        target: RightDetailTarget?,
        inspectorContent: AnyView?
    ) -> some View {
        let radius = TabletGlassPanelStyle.rightPanelCornerRadius(
            concentric: concentricPanelRadius,
            hasVerticalRail: hasVerticalRail
        )
        return rightPanel(target, inspectorContent)
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .modifier(FloatingGlassPanelModifier(cornerRadius: radius))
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
