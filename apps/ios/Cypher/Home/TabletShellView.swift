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
    /// Outer breathing margin around floating glass cards.
    static let outerInset: CGFloat = 10
    /// Breathing gap between a docked glass card and the center canvas.
    static let canvasGap: CGFloat = 4
}

/// Applies iOS Liquid Glass rounded-card chrome to a docked or drawer side panel.
private struct FloatingGlassPanelModifier: ViewModifier {
    let isDrawer: Bool
    let cornerRadius: CGFloat?

    func body(content: Content) -> some View {
        if let cornerRadius {
            let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            styled(content: content, shape: shape)
                .overlay {
                    shape.strokeBorder(strokeColor, lineWidth: 0.5)
                }
        } else {
            let shape = ConcentricRectangle(
                corners: .concentric(minimum: .fixed(TabletGlassPanelStyle.minimumCornerRadius)),
                isUniform: true)
            styled(content: content, shape: shape)
                .overlay {
                    shape.stroke(strokeColor, lineWidth: 0.5)
                        .clipShape(shape)
                }
        }
    }

    private func styled<S: Shape>(content: Content, shape: S) -> some View {
        content
            .clipShape(shape)
            .glassEffect(
                .regular.tint(Theme.surface.opacity(isDrawer ? 0.80 : 0.62)),
                in: shape
            )
            .shadow(
                color: Color.black.opacity(isDrawer ? 0.18 : 0.08),
                radius: isDrawer ? 22 : 12,
                x: 0,
                y: isDrawer ? 6 : 3
            )
            .environment(\.hostedInGlassPanel, true)
    }

    private var strokeColor: Color {
        Theme.adaptive(
            light: Color.black.opacity(0.06),
            dark: Color.white.opacity(0.11))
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
    @ViewBuilder var sidebarHeader: SidebarHeader
    @ViewBuilder var sidebarContent: SidebarContent
    @ViewBuilder var canvas: Canvas
    @ViewBuilder var rightPanel: RightPanel

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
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
                    rightPanelContainer(width: liveTier.rightPanelWidth, isDrawer: false)
                        .padding(.top, inset)
                        .padding(.leading, gap)
                        .padding(.trailing, inset)
                        .padding(.bottom, inset)
                        .ignoresSafeArea(edges: .bottom)
                        .zIndex(1)
                        .transition(.move(edge: .trailing).combined(with: .opacity))
                }
            }
            .padding(.top, occlusionInsets.top)
            .padding(.leading, occlusionInsets.leading)
            .padding(.bottom, occlusionInsets.bottom)
            .padding(.trailing, occlusionInsets.trailing)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.bg.ignoresSafeArea())

            if showsScrim {
                Color.black.opacity(0.20)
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
                    rightPanelContainer(width: liveTier.rightPanelWidth, isDrawer: true)
                        .padding(.top, occlusionInsets.top + inset)
                        .padding(.trailing, occlusionInsets.trailing + inset)
                        .padding(.bottom, occlusionInsets.bottom + inset)
                        .ignoresSafeArea(edges: .bottom)
                        .transition(.move(edge: .trailing).combined(with: .opacity))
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

    private func rightPanelContainer(width: CGFloat, isDrawer: Bool) -> some View {
        rightPanel
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .modifier(FloatingGlassPanelModifier(isDrawer: isDrawer, cornerRadius: concentricPanelRadius))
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
