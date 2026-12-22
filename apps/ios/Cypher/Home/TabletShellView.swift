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
    @ViewBuilder var sidebarHeader: SidebarHeader
    @ViewBuilder var sidebarContent: SidebarContent
    @ViewBuilder var canvas: Canvas
    @ViewBuilder var rightPanel: RightPanel

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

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
                    hairline
                }

                canvas
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()

                if showsDockedRight {
                    hairline
                    rightPanelContainer(width: liveTier.rightPanelWidth)
                        .transition(.move(edge: .trailing))
                }
            }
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
                        .overlay(alignment: .trailing) { hairline }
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
                        .overlay(alignment: .leading) { hairline }
                        .shadow(color: Color.black.opacity(0.16), radius: 20, x: -4, y: 0)
                        .transition(.move(edge: .trailing))
                }
            }
            .zIndex(2)
        }
        .motionAnimation(Motion.resize, value: layout)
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
    }

    private func rightPanelContainer(width: CGFloat) -> some View {
        rightPanel
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .clipped()
            .background(Theme.bg.ignoresSafeArea(edges: [.top, .bottom, .trailing]))
    }

    private var hairline: some View {
        Rectangle()
            .fill(Theme.border)
            .frame(width: 1)
            .ignoresSafeArea(edges: [.top, .bottom])
    }
}

/// Hosts a live session (or read-only hidden workspace thread) inside the
/// tablet shell's Right Detail Panel with its own isolated `NavigationStack`,
/// no duplicate sidebar toggle, and an explicit Close button.
struct RightPanelSessionHost: View {
    @Environment(AppModel.self) private var model
    let chatId: String
    var readOnlyThread = false
    let close: () -> Void

    @State private var sessionPath: [Route]

    init(chatId: String, readOnlyThread: Bool = false, close: @escaping () -> Void) {
        self.chatId = chatId
        self.readOnlyThread = readOnlyThread
        self.close = close
        _sessionPath = State(initialValue: [.chat(chatId)])
    }

    var body: some View {
        let isReadOnly = readOnlyThread || model.chat(id: chatId)?.isReadOnlyThread == true
        NavigationStack(path: pushed) {
            Group {
                if isReadOnly {
                    BotThreadPage(chatId: chatId)
                } else {
                    SessionView(chatId: chatId, path: $sessionPath)
                        .id(chatId)
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Close", systemImage: "xmark", action: close)
                        .accessibilityIdentifier("right-panel-close")
                }
            }
            .navigationDestination(for: Route.self) { route in
                RouteDestination(route: route, path: $sessionPath)
            }
        }
        // Keep the nested right-panel session isolated from the main shell's
        // sidebar toggle and inspector slot.
        .environment(\.tabletShell, nil)
        .environment(\.detailInspector, nil)
        .onChange(of: sessionPath.isEmpty) { _, empty in
            if empty { close() }
        }
    }

    private var pushed: Binding<[Route]> {
        Binding(
            get: { Array(sessionPath.dropFirst()) },
            set: { sessionPath = Array(sessionPath.prefix(1)) + $0 })
    }
}
