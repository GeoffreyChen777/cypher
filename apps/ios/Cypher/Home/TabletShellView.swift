// 3-zone tablet & foldable shell for non-compact tiers (`.portraitOverlay`,
// `.twoColumn`, `.threeColumn`). Replaces `NavigationSplitView` so iPhone Duo
// unfolded portrait/landscape and iPad render desktop-parity zones without
// stretched split columns, double headers, or competing navigation chrome.

import SwiftUI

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

    var body: some View {
        let layout = shell.effectiveState(for: liveTier)
        let showsDockedLeft = layout.leftPresentation == .docked
        let showsLeftDrawer = layout.leftPresentation == .drawer
        let showsDockedRight = layout.rightPresentation == .docked && hasRightPanelContent
        let showsRightDrawer = layout.rightPresentation == .drawer && hasRightPanelContent
        let showsScrim = showsLeftDrawer || showsRightDrawer

        ZStack {
            HStack(spacing: 0) {
                if showsDockedLeft {
                    leftSidebar(width: liveTier.leftSidebarWidth)
                        .transition(.move(edge: .leading))
                }

                canvas
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()

                if showsDockedRight {
                    rightPanelContainer(width: liveTier.rightPanelWidth)
                        .transition(.move(edge: .trailing))
                }
            }
            .clipped()
            .padding(.top, occlusionInsets.top)
            .padding(.leading, occlusionInsets.leading)
            .padding(.bottom, occlusionInsets.bottom)
            .padding(.trailing, occlusionInsets.trailing)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.bg.ignoresSafeArea())

            if showsScrim {
                Color.black.opacity(0.28)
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
                    leftSidebar(width: liveTier.leftSidebarWidth)
                        .padding(.top, occlusionInsets.top)
                        .padding(.leading, occlusionInsets.leading)
                        .padding(.bottom, occlusionInsets.bottom)
                        .background(Theme.surface.ignoresSafeArea(edges: [.top, .bottom, .leading]))
                        .shadow(color: Color.black.opacity(0.16), radius: 20, x: 4, y: 0)
                        .transition(.move(edge: .leading))
                }
            }
            .zIndex(2)

            ZStack(alignment: .trailing) {
                Color.clear
                    .allowsHitTesting(false)
                if showsRightDrawer {
                    rightPanelContainer(width: liveTier.rightPanelWidth)
                        .padding(.top, occlusionInsets.top)
                        .padding(.trailing, occlusionInsets.trailing)
                        .padding(.bottom, occlusionInsets.bottom)
                        .background(Theme.bg.ignoresSafeArea(edges: [.top, .bottom, .trailing]))
                        .shadow(color: Color.black.opacity(0.16), radius: 20, x: -4, y: 0)
                        .transition(.move(edge: .trailing))
                }
            }
            .zIndex(2)
        }
        // Shell chrome already cleared outer occlusions so children do not double-pad.
        .environment(\.duoOcclusionInsets, .zero)
        .animation(animateLayout && !reduceMotion ? Motion.resize : nil, value: layout)
        .task {
            await Task.yield()
            animateLayout = true
        }
    }

    private func leftSidebar(width: CGFloat) -> some View {
        VStack(spacing: 0) {
            sidebarHeader
            Rectangle()
                .fill(Theme.border)
                .frame(height: 1)
            sidebarContent
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .background(Theme.surface.ignoresSafeArea(edges: [.top, .bottom, .leading]))
        .overlay(alignment: .trailing) { hairline }
    }

    private func rightPanelContainer(width: CGFloat) -> some View {
        rightPanel
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .clipped()
            .background(Theme.bg.ignoresSafeArea(edges: [.top, .bottom, .trailing]))
            .overlay(alignment: .leading) { hairline }
    }

    private var hairline: some View {
        Rectangle()
            .fill(Theme.border)
            .frame(width: 1)
            .ignoresSafeArea(edges: [.top, .bottom])
    }
}
