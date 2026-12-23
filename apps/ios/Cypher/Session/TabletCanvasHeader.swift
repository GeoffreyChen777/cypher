// Self-owned compact top header bar for the center canvas on tablet and iPhone
// Duo tiers (`.threeColumn`, `.twoColumn`, `.portraitOverlay`).
//
// Rendering the canvas header directly inside the center column while hiding
// the system horizontal navigation bar prevents iOS 27's Vertical Bar on iPhone
// Duo from swallowing the workspace/session title, while matching the desktop's
// compact chrome (`Theme.bg`, 1pt `Theme.border` hairline, neutral active state,
// zero colored borders or glows).

import SwiftUI

/// Compact (~48pt) primary canvas header rendered inside the tablet center
/// column when `tabletShell != nil && shellTier.isTabletShell`.
struct TabletCanvasHeader<Title: View, Trailing: View>: View {
    let shell: TabletShellController
    var showBack = false
    var onBack: (() -> Void)? = nil
    var onReturnToParent: (() -> Void)? = nil
    @ViewBuilder var title: Title
    @ViewBuilder var trailing: Trailing

    @Environment(\.duoVerticalRail) private var duoVerticalRail

    static var minHeight: CGFloat { 48 }

    var body: some View {
        let usesVerticalRail = duoVerticalRail.isActive
        GlassEffectContainer(spacing: 8) {
            HStack(spacing: 8) {
                if showBack, let onBack {
                    CanvasHeaderIconButton(
                        symbol: "chevron.left",
                        label: "Back",
                        identifier: "canvas-back",
                        action: onBack
                    )
                    .glassEffect(.regular.interactive(), in: Circle())
                }
                if !usesVerticalRail {
                    CanvasHeaderSidebarSlot(shell: shell)
                }
                if let onReturnToParent {
                    CanvasHeaderIconButton(
                        symbol: "arrow.turn.up.left",
                        label: "Return to parent session",
                        identifier: "return-to-parent",
                        action: onReturnToParent
                    )
                    .glassEffect(.regular.interactive(), in: Circle())
                }
                title
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .layoutPriority(1)
                if !usesVerticalRail, Trailing.self != EmptyView.self {
                    HStack(spacing: 2) {
                        trailing
                    }
                    .padding(.horizontal, 4)
                    .padding(.vertical, 2)
                    .glassEffect(.regular.interactive(), in: Capsule())
                    .fixedSize(horizontal: true, vertical: false)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
            .padding(.bottom, 6)
            .frame(minHeight: Self.minHeight)
            .background(Theme.bg.ignoresSafeArea(edges: .top))
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tablet-canvas-header")
    }
}

extension TabletCanvasHeader where Trailing == EmptyView {
    init(
        shell: TabletShellController,
        showBack: Bool = false,
        onBack: (() -> Void)? = nil,
        onReturnToParent: (() -> Void)? = nil,
        @ViewBuilder title: () -> Title
    ) {
        self.init(
            shell: shell,
            showBack: showBack,
            onBack: onBack,
            onReturnToParent: onReturnToParent,
            title: title
        ) {
            EmptyView()
        }
    }
}

/// Compact title + optional subtitle stack for non-workspace canvas headers
/// (sessions, projects, new session, and empty placeholders).
struct CanvasHeaderTitle: View {
    let title: String
    var subtitle: String? = nil
    var encryption: EncryptionBadge = .none
    var encryptionHost = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            HStack(spacing: 3) {
                Text(title)
                    .font(Theme.sans(13.5, weight: .semibold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .accessibilityAddTraits(.isHeader)
                if encryption != .none {
                    EncryptedHeaderMark(badge: encryption, host: encryptionHost)
                }
            }
            if let subtitle, !subtitle.isEmpty {
                Text(subtitle)
                    .font(Theme.sans(11))
                    .foregroundStyle(Theme.textMuted.opacity(0.72))
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
    }
}

/// Compact neutral icon button for `TabletCanvasHeader`. Uses a subtle neutral
/// fill (`Theme.text.opacity(0.08)`) when active and an optional quiet amber
/// dot only for closed-panel `Needs you` attention.
struct CanvasHeaderIconButton: View {
    let symbol: String
    let label: String
    var value = ""
    var active = false
    var showAttentionDot = false
    var identifier: String? = nil
    var disabled = false
    var shortcut: KeyboardShortcut? = nil
    let action: () -> Void

    var body: some View {
        button
            .modifier(OptionalKeyboardShortcut(shortcut: shortcut))
            .modifier(OptionalAccessibilityIdentifier(identifier: identifier))
    }

    private var button: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 14.5, weight: .medium))
                .foregroundStyle(disabled ? Theme.textFaint : (active ? Theme.text : Theme.textMuted))
                .frame(width: 32, height: 32)
                .background(
                    active ? Theme.text.opacity(0.09) : Color.clear,
                    in: Circle()
                )
                .overlay(alignment: .topTrailing) {
                    if showAttentionDot {
                        Circle()
                            .fill(Theme.warning)
                            .frame(width: 6.5, height: 6.5)
                            .offset(x: -4, y: 4)
                            .accessibilityHidden(true)
                    }
                }
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .disabled(disabled)
        .accessibilityLabel(label)
        .accessibilityValue(value)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// Compact ellipsis menu button matching `CanvasHeaderIconButton` geometry.
struct CanvasHeaderMenuButton<MenuContent: View>: View {
    let label: String
    let identifier: String
    var symbol = "ellipsis"
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        Menu {
            menuContent
        } label: {
            Image(systemName: symbol)
                .font(.system(size: 14.5, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 32, height: 32)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityLabel(label)
        .accessibilityIdentifier(identifier)
    }
}

/// 40×40pt icon button styled for iPhone Duo's right Vertical Bar glass pill.
struct DuoVerticalRailIconButton: View {
    let symbol: String
    let label: String
    var value = ""
    var active = false
    var badgeCount = 0
    var identifier: String? = nil
    var disabled = false
    var shortcut: KeyboardShortcut? = nil
    let action: () -> Void

    var body: some View {
        button
            .modifier(OptionalKeyboardShortcut(shortcut: shortcut))
            .modifier(OptionalAccessibilityIdentifier(identifier: identifier))
    }

    private var button: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 16.5, weight: active ? .semibold : .medium))
                .foregroundStyle(disabled ? Theme.textFaint : (active ? Theme.text : Theme.text.opacity(0.84)))
                .frame(width: 40, height: 40)
                .background(active ? Theme.text.opacity(0.13) : Color.clear, in: Circle())
                .overlay(alignment: .topTrailing) {
                    if badgeCount > 0 {
                        Text("\(badgeCount)")
                            .font(.system(size: 10, weight: .bold))
                            .monospacedDigit()
                            .foregroundStyle(.white)
                            .padding(.horizontal, 4.5)
                            .frame(minWidth: 16, minHeight: 16)
                            .background(Theme.warning, in: Capsule())
                            .offset(x: 3, y: -1)
                            .accessibilityHidden(true)
                    }
                }
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .accessibilityLabel(label)
        .accessibilityValue(value)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// 40×40pt menu button styled for iPhone Duo's right Vertical Bar glass pill.
struct DuoVerticalRailMenuButton<MenuContent: View>: View {
    let label: String
    let identifier: String
    var symbol = "ellipsis"
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        Menu {
            menuContent
        } label: {
            Image(systemName: symbol)
                .font(.system(size: 16.5, weight: .medium))
                .foregroundStyle(Theme.text.opacity(0.86))
                .frame(width: 40, height: 40)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityIdentifier(identifier)
    }
}

/// Isolates `shell.showsSidebarToggle` observation from `TabletCanvasHeader`.
struct CanvasHeaderSidebarSlot: View {
    let shell: TabletShellController

    var body: some View {
        if shell.showsSidebarToggle {
            CanvasHeaderSidebarToggleButton(shell: shell)
                .glassEffect(.regular.interactive(), in: Circle())
        }
    }
}

/// Leading sidebar toggle styled for `TabletCanvasHeader`. Shown only when the
/// left sidebar is not docked (`shell.showsSidebarToggle`).
struct CanvasHeaderSidebarToggleButton: View {
    let shell: TabletShellController

    var body: some View {
        CanvasHeaderIconButton(
            symbol: "sidebar.leading",
            label: shell.isLeftSidebarVisible ? "Hide Sidebar" : "Show Sidebar",
            active: shell.isLeftSidebarDrawer,
            identifier: "sidebar-toggle"
        ) {
            shell.toggleLeftSidebar()
        }
    }
}

private struct OptionalKeyboardShortcut: ViewModifier {
    let shortcut: KeyboardShortcut?

    func body(content: Content) -> some View {
        if let shortcut {
            content.keyboardShortcut(shortcut)
        } else {
            content
        }
    }
}

private struct OptionalAccessibilityIdentifier: ViewModifier {
    let identifier: String?

    func body(content: Content) -> some View {
        if let identifier, !identifier.isEmpty {
            content.accessibilityIdentifier(identifier)
        } else {
            content
        }
    }
}
