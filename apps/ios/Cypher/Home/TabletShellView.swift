// 3-zone tablet & foldable shell for non-compact tiers (`.portraitOverlay`,
// `.twoColumn`, `.threeColumn`). Replaces `NavigationSplitView` so iPhone Duo
// unfolded portrait/landscape and iPad render desktop-parity zones as floating
// iOS Liquid Glass rounded cards without mechanical divider walls.

import SwiftUI

extension EnvironmentValues {
    /// True while a view is hosted inside a floating Liquid Glass side panel
    /// (`TabletShellView` left sidebar or right detail card) so child pages
    /// keep their backgrounds transparent instead of painting opaque slabs
    /// over the glass.
    @Entry var hostedInGlassPanel = false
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

/// Applies native iOS Liquid Glass rounded-card chrome to a docked or drawer side panel.
private struct FloatingGlassPanelModifier: ViewModifier {
    let isDrawer: Bool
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
            .shadow(
                color: Color.black.opacity(isDrawer ? 0.14 : 0),
                radius: isDrawer ? 18 : 0,
                x: 0,
                y: isDrawer ? 4 : 0
            )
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

/// Restrained atmospheric light field rendered strictly behind the docked left
/// sidebar so native `.glassEffect(.regular)` refracts real tonal depth and
/// specular edge highlights (mirroring how desktop macOS wallpaper shines
/// behind the sidebar) while fading completely to `Theme.bg` before the center
/// chat canvas begins. Glides monotonically with center-canvas scroll via a
/// seamless two-tile vertical parallax loop driven by `CanvasScrollAmbientModel`.
private struct SidebarAmbientBackdrop: View {
    let workspaceHue: Double?
    let width: CGFloat
    let ambientScroll: CanvasScrollAmbientModel

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let palette = AmbientPalette(workspaceHue: workspaceHue, isDark: colorScheme == .dark)
        let scrollY = ambientScroll.scrollY

        GeometryReader { proxy in
            let tileHeight = SidebarAmbientParallax.tileHeight(for: proxy.size.height)
            let yOffset = SidebarAmbientParallax.wrappedOffset(
                scrollY: scrollY,
                tileHeight: tileHeight,
                reduceMotion: reduceMotion
            )

            VStack(spacing: 0) {
                ambientTile(palette: palette, width: proxy.size.width, height: tileHeight)
                ambientTile(palette: palette, width: proxy.size.width, height: tileHeight)
            }
            .offset(y: yOffset)
            .frame(width: proxy.size.width, height: proxy.size.height, alignment: .top)
            .clipped()
        }
        .frame(width: max(0, width))
        .frame(maxHeight: .infinity)
        .mask {
            LinearGradient(
                stops: [
                    .init(color: .white.opacity(0.55), location: 0.0),
                    .init(color: .white, location: 0.08),
                    .init(color: .white.opacity(0.96), location: 0.78),
                    .init(color: .white.opacity(0.45), location: 0.92),
                    .init(color: .clear, location: 1.0),
                ],
                startPoint: .leading,
                endPoint: .trailing
            )
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    /// One vertically tileable ambient unit: Row 0 (`y = 0`) and Row 3 (`y = 1`)
    /// share identical colors and X coordinates so stacking two tiles creates a
    /// seamless infinite light ribbon with zero visible join.
    private func ambientTile(palette: AmbientPalette, width w: CGFloat, height h: CGFloat) -> some View {
        ZStack(alignment: .topLeading) {
            MeshGradient(
                width: 3,
                height: 4,
                points: [
                    SIMD2(0.00, 0.00), SIMD2(0.56, 0.00), SIMD2(1.00, 0.00),
                    SIMD2(0.00, 0.33), SIMD2(0.42, 0.36), SIMD2(1.00, 0.34),
                    SIMD2(0.00, 0.67), SIMD2(0.50, 0.68), SIMD2(1.00, 0.66),
                    SIMD2(0.00, 1.00), SIMD2(0.56, 1.00), SIMD2(1.00, 1.00),
                ],
                colors: palette.meshColors
            )

            // Soft overlapping silk-like light pools tucked well inside the tile
            // so their blur tails clear the join while giving crisp glass-rim
            // parallax motion as the canvas scrolls.
            Ellipse()
                .fill(palette.upperPool)
                .frame(width: w * 1.05, height: h * 0.30)
                .rotationEffect(.degrees(-14))
                .offset(x: -w * 0.06, y: h * 0.14)
                .blur(radius: 32)

            Ellipse()
                .fill(palette.highlightRibbon)
                .frame(width: w * 0.88, height: h * 0.18)
                .rotationEffect(.degrees(-18))
                .offset(x: w * 0.08, y: h * 0.41)
                .blur(radius: 26)

            Ellipse()
                .fill(palette.lowerPool)
                .frame(width: w * 1.02, height: h * 0.30)
                .rotationEffect(.degrees(16))
                .offset(x: -w * 0.04, y: h * 0.56)
                .blur(radius: 32)
        }
        .frame(width: max(0, w), height: h)
    }

    private struct AmbientPalette {
        let meshColors: [Color]
        let upperPool: Color
        let lowerPool: Color
        let highlightRibbon: Color

        init(workspaceHue: Double?, isDark: Bool) {
            let isTinted = workspaceHue != nil
            let baseHue = Self.wrapHue(workspaceHue ?? 236)
            let warmHue = Self.wrapHue(baseHue - 30)
            let coolHue = Self.wrapHue(baseHue + 28)
            let bg = isDark ? grey(0x12) : Color.white

            if isDark {
                let c = isTinted ? 0.078 : 0.024
                let edgeLeft = oklch(0.24, c * 0.72, baseHue)
                let edgeMid = oklch(0.19, c * 0.42, baseHue)
                meshColors = [
                    edgeLeft, edgeMid, bg,
                    oklch(0.31, c * 1.00, warmHue), oklch(0.22, c * 0.48, baseHue), bg,
                    oklch(0.29, c * 0.95, coolHue), oklch(0.17, c * 0.36, coolHue), bg,
                    edgeLeft, edgeMid, bg,
                ]
                upperPool = oklch(0.35, c * 1.05, warmHue).opacity(isTinted ? 0.40 : 0.30)
                lowerPool = oklch(0.32, c * 1.05, coolHue).opacity(isTinted ? 0.38 : 0.28)
                highlightRibbon = oklch(0.48, c * 0.45, baseHue).opacity(isTinted ? 0.18 : 0.16)
            } else {
                let c = isTinted ? 0.056 : 0.020
                let edgeLeft = oklch(0.89, c * 0.72, baseHue)
                let edgeMid = oklch(0.95, c * 0.35, baseHue)
                meshColors = [
                    edgeLeft, edgeMid, bg,
                    oklch(0.84, c * 1.05, warmHue), oklch(0.96, c * 0.26, baseHue), bg,
                    oklch(0.85, c * 1.00, coolHue), oklch(0.93, c * 0.46, coolHue), bg,
                    edgeLeft, edgeMid, bg,
                ]
                upperPool = oklch(0.81, c * 1.15, warmHue).opacity(isTinted ? 0.44 : 0.36)
                lowerPool = oklch(0.82, c * 1.10, coolHue).opacity(isTinted ? 0.42 : 0.34)
                highlightRibbon = Color.white.opacity(0.75)
            }
        }

        private static func wrapHue(_ degrees: Double) -> Double {
            let mod = degrees.truncatingRemainder(dividingBy: 360)
            return mod < 0 ? mod + 360 : mod
        }
    }
}

/// Leading toolbar button on tablet tiers that toggles the left sidebar
/// (collapses/restores when docked; opens/closes the slide-over drawer when
/// hidden or auto-tucked).
struct SidebarToggleButton: View {
    let shell: TabletShellController
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Button {
            withAnimation(reduceMotion ? nil : Motion.resize) {
                shell.toggleLeftSidebar()
            }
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
    /// Whether the right detail host currently has content to render.
    let hasRightPanelContent: Bool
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
    @ViewBuilder var rightPanel: RightPanel

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.duoVerticalRail) private var duoVerticalRail
    /// Suppresses `Motion.resize` on the initial mount pass so cold launch
    /// (including deep links and `-sheet` launch specs) settles directly into
    /// its target column layout instead of sliding panels out/in on frame 1.
    @State private var animateLayout = false
    /// Bezel-concentric corner radius measured from the window's physical
    /// display corners at `TabletGlassPanelStyle.outerInset`, shared by both
    /// Left Sidebar and Right Detail Panel so their corners match harmoniously.
    @State private var concentricPanelRadius: CGFloat?

    var body: some View {
        let layout = shell.effectiveState(for: liveTier)
        let showsDockedLeft = layout.leftPresentation == .docked
        let showsLeftDrawer = layout.leftPresentation == .drawer
        let showsDockedRight = layout.rightPresentation == .docked && hasRightPanelContent
        let showsRightDrawer = layout.rightPresentation == .drawer && hasRightPanelContent
        let showsScrim = showsLeftDrawer || showsRightDrawer
        let inset = TabletGlassPanelStyle.outerInset
        let gap = TabletGlassPanelStyle.canvasGap
        let hasVerticalRail = duoVerticalRail.isActive
        let rightWidth = TabletGlassPanelStyle.rightPanelWidth(for: liveTier, hasVerticalRail: hasVerticalRail)
        let rightTrailingInset = TabletGlassPanelStyle.rightPanelTrailingInset(hasVerticalRail: hasVerticalRail)
        let rightCanvasGap = hasVerticalRail ? TabletGlassPanelStyle.duoRightCanvasGap : gap

        ZStack {
            HStack(spacing: 0) {
                if showsDockedLeft {
                    leftSidebar(width: liveTier.leftSidebarWidth, isDrawer: false)
                        .padding(.top, inset)
                        .padding(.leading, inset)
                        .padding(.trailing, gap)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(edges: .bottom)
                        .zIndex(1)
                        .transition(.move(edge: .leading).combined(with: .opacity))
                }

                canvas
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()
                    .zIndex(0)

                if showsDockedRight {
                    rightPanelContainer(width: rightWidth, isDrawer: false, hasVerticalRail: hasVerticalRail)
                        .padding(.top, inset)
                        .padding(.leading, rightCanvasGap)
                        .padding(.trailing, rightTrailingInset)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(edges: .bottom)
                        .zIndex(1)
                        .transition(
                            .asymmetric(
                                insertion: .move(edge: .trailing)
                                    .combined(with: .scale(scale: 0.97, anchor: .trailing))
                                    .combined(with: .opacity),
                                removal: .move(edge: .trailing).combined(with: .opacity)))
                }
            }
            .padding(.top, occlusionInsets.top)
            .padding(.leading, occlusionInsets.leading)
            .padding(.bottom, occlusionInsets.bottom)
            .padding(.trailing, occlusionInsets.trailing)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background {
                ZStack(alignment: .leading) {
                    Theme.bg
                    if showsDockedLeft {
                        SidebarAmbientBackdrop(
                            workspaceHue: sidebarAmbientHue,
                            width: occlusionInsets.leading + inset + liveTier.leftSidebarWidth + gap,
                            ambientScroll: shell.ambientScroll
                        )
                        .transition(.opacity)
                    }
                }
                .ignoresSafeArea()
            }

            if showsScrim {
                Theme.adaptive(light: Color.black.opacity(0.14), dark: Color.black.opacity(0.28))
                    .ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture {
                        withAnimation(reduceMotion ? nil : Motion.resize) {
                            shell.dismissDrawers()
                        }
                    }
                    .transition(.opacity)
                    .accessibilityLabel("Dismiss panel")
                    .accessibilityAddTraits(.isButton)
                    .accessibilityIdentifier("shell-scrim")
                    .zIndex(1)
            }

            // Dedicated leading/trailing ZStacks keep `.move(edge:)` scoped to
            // the drawer's exact width instead of sliding across the full window.
            ZStack(alignment: .leading) {
                Color.clear
                    .allowsHitTesting(false)
                if showsLeftDrawer {
                    leftSidebar(width: liveTier.leftSidebarWidth, isDrawer: true)
                        .padding(.top, occlusionInsets.top + inset)
                        .padding(.leading, occlusionInsets.leading + inset)
                        .padding(.bottom, occlusionInsets.bottom + inset)
                        .ignoresSafeArea(edges: .bottom)
                        .transition(.move(edge: .leading).combined(with: .opacity))
                }
            }
            .zIndex(2)

            ZStack(alignment: .trailing) {
                Color.clear
                    .allowsHitTesting(false)
                if showsRightDrawer {
                    rightPanelContainer(width: rightWidth, isDrawer: true, hasVerticalRail: hasVerticalRail)
                        .padding(.top, occlusionInsets.top + inset)
                        .padding(.trailing, occlusionInsets.trailing + rightTrailingInset)
                        .padding(.bottom, occlusionInsets.bottom + inset)
                        .ignoresSafeArea(edges: .bottom)
                        .transition(
                            .asymmetric(
                                insertion: .move(edge: .trailing)
                                    .combined(with: .scale(scale: 0.97, anchor: .trailing))
                                    .combined(with: .opacity),
                                removal: .move(edge: .trailing).combined(with: .opacity)))
                }
            }
            .zIndex(2)
        }
        // Shell chrome already cleared outer occlusions so children do not double-pad.
        .environment(\.duoOcclusionInsets, .zero)
        .background {
            concentricRadiusProbe
        }
        .animation(animateLayout && !reduceMotion ? Motion.resize : nil, value: layout)
        .animation(animateLayout && !reduceMotion ? Motion.fadeQuick : nil, value: sidebarAmbientHue)
        .task {
            await Task.yield()
            animateLayout = true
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

    private func leftSidebar(width: CGFloat, isDrawer: Bool) -> some View {
        VStack(spacing: 0) {
            sidebarHeader
            sidebarContent
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .modifier(FloatingGlassPanelModifier(isDrawer: isDrawer, cornerRadius: concentricPanelRadius))
    }

    private func rightPanelContainer(width: CGFloat, isDrawer: Bool, hasVerticalRail: Bool) -> some View {
        let radius = TabletGlassPanelStyle.rightPanelCornerRadius(
            concentric: concentricPanelRadius,
            hasVerticalRail: hasVerticalRail
        )
        return
            rightPanel
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .modifier(FloatingGlassPanelModifier(isDrawer: isDrawer, cornerRadius: radius))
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

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let pillWidth: CGFloat = 48
        let edgeOffset = max(4, metrics.centerFromEdge - pillWidth / 2)
        let isLeading = metrics.edge == .leading
        let layout = shell.effectiveState(for: shell.tier)
        let sidebarVisible = layout.leftPresentation != .hidden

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

                    Button {
                        withAnimation(reduceMotion ? nil : Motion.resize) {
                            shell.toggleLeftSidebar()
                        }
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
