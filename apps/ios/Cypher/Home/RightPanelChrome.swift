// Unified 48pt self-owned header chrome for the tablet and iPhone Duo Right
// Detail Panel. Replaces the oversized phone `UINavigationBar` + competing
// Liquid Glass toolbar capsules inside the floating detail card so the header
// aligns on the exact 48pt baseline of `TabletCanvasHeader`, keeps page actions
// ahead of the quiet frameless close control, and leaves iPhone Duo's right
// Vertical Bar as the sole Liquid Glass control anchor on the right edge.

import SwiftUI

/// Action wrapper for closing the tablet/Duo Right Detail Panel, avoiding
/// raw-closure `@Entry` diagnostics while supporting `close?()` call syntax.
struct RightPanelCloseAction {
    let perform: () -> Void
    func callAsFunction() { perform() }
}

/// Observable interactivity gate owned by `TabletShellView` so toggling the
/// persistent Right Detail Panel updates only leaf shortcut and session-tracking
/// modifiers instead of broadcasting an `EnvironmentValues` diff down the
/// entire right-panel subtree on frame 0.
@MainActor
@Observable
final class RightPanelInteractivityGate {
    var isInteractive: Bool

    init(isInteractive: Bool = true) {
        self.isInteractive = isInteractive
    }
}

extension EnvironmentValues {
    /// Closes the enclosing tablet/Duo Right Detail Panel (`nil` on compact phone sheets).
    @Entry var rightPanelClose: RightPanelCloseAction? = nil
    /// True when the current screen was pushed onto a right-panel `NavigationStack`
    /// sub-drill so `RightPanelHeader` displays a quiet leading back chevron.
    @Entry var rightPanelIsSubpage = false
    /// Constant reference-type interactivity gate owned by `TabletShellView`
    /// (`nil` outside the persistent tablet/Duo right panel, where leaf views
    /// fall back to `rightPanelInteractive`).
    @Entry var rightPanelInteractivityGate: RightPanelInteractivityGate? = nil
    /// Fallback boolean interactivity value for compact sheets or test fixtures
    /// that do not supply a `RightPanelInteractivityGate`.
    @Entry var rightPanelInteractive = true
}

extension View {
    /// Attaches a bottom action footer: docked cleanly below the clipped
    /// scrollable content in a `VStack(spacing: 0)` when hosted inside a
    /// floating Liquid Glass panel (so scrolled rows clip cleanly at the footer
    /// hairline and never bleed behind translucent buttons), or via
    /// `.safeAreaInset(edge: .bottom, spacing: 0)` on compact phone sheets.
    func glassPanelFooter<Footer: View>(@ViewBuilder _ footer: @escaping () -> Footer) -> some View {
        modifier(GlassPanelFooterModifier(footer: footer))
    }
}

private struct GlassPanelFooterModifier<Footer: View>: ViewModifier {
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @ViewBuilder var footer: () -> Footer

    func body(content: Content) -> some View {
        if hostedInGlassPanel {
            VStack(spacing: 0) {
                content
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()
                footer()
            }
        } else {
            content.safeAreaInset(edge: .bottom, spacing: 0, content: footer)
        }
    }
}

/// Shared 48pt left-aligned header bar rendered at the top of every Right
/// Detail Panel screen when `hostedInGlassPanel == true`.
struct RightPanelHeader<Leading: View, Trailing: View>: View {
    var showBack = false
    var onBack: (() -> Void)? = nil
    var closeIdentifier = "board-close"
    var onClose: (() -> Void)? = nil
    @ViewBuilder var leading: Leading
    @ViewBuilder var trailing: Trailing

    @Environment(\.displayScale) private var displayScale

    static var minHeight: CGFloat { TabletCanvasHeader<EmptyView, EmptyView>.minHeight }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                if showBack, let onBack {
                    RightPanelIconButton(
                        symbol: "chevron.left",
                        label: "Back",
                        identifier: "right-panel-back",
                        size: 28,
                        symbolSize: 13.5,
                        action: onBack)
                }

                leading
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .layoutPriority(1)

                HStack(spacing: 2) {
                    trailing
                    if let onClose {
                        RightPanelIconButton(
                            symbol: "xmark",
                            label: "Close",
                            tint: Theme.textFaint,
                            identifier: closeIdentifier,
                            size: 28,
                            symbolSize: 12.5,
                            action: onClose
                        )
                        .modifier(RightPanelOptionalCancelShortcut())
                    }
                }
                .fixedSize(horizontal: true, vertical: false)
            }
            .padding(.leading, showBack ? 10 : 16)
            .padding(.trailing, 12)
            .padding(.top, 10)
            .padding(.bottom, 6)
            .frame(minHeight: Self.minHeight)

            // Inset hairline matching desktop `panel.rs` so the rule stops
            // where the content does instead of colliding with rounded corners.
            Rectangle()
                .fill(Theme.border)
                .frame(height: 1 / displayScale)
                .padding(.horizontal, 16)
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("right-panel-header")
    }
}

extension RightPanelHeader where Leading == RightPanelTitleLabel {
    init(
        title: String,
        symbol: String? = nil,
        tint: Color = Theme.textMuted,
        accentGlyphBackground: Bool = false,
        badgeCount: Int = 0,
        showBack: Bool = false,
        onBack: (() -> Void)? = nil,
        closeIdentifier: String = "board-close",
        onClose: (() -> Void)? = nil,
        @ViewBuilder trailing: () -> Trailing
    ) {
        self.init(
            showBack: showBack,
            onBack: onBack,
            closeIdentifier: closeIdentifier,
            onClose: onClose,
            leading: {
                RightPanelTitleLabel(
                    title: title,
                    symbol: showBack ? nil : symbol,
                    tint: tint,
                    accentGlyphBackground: accentGlyphBackground,
                    badgeCount: badgeCount)
            },
            trailing: trailing)
    }
}

extension RightPanelHeader where Leading == RightPanelTitleLabel, Trailing == EmptyView {
    init(
        title: String,
        symbol: String? = nil,
        tint: Color = Theme.textMuted,
        accentGlyphBackground: Bool = false,
        badgeCount: Int = 0,
        showBack: Bool = false,
        onBack: (() -> Void)? = nil,
        closeIdentifier: String = "board-close",
        onClose: (() -> Void)? = nil
    ) {
        self.init(
            title: title,
            symbol: symbol,
            tint: tint,
            accentGlyphBackground: accentGlyphBackground,
            badgeCount: badgeCount,
            showBack: showBack,
            onBack: onBack,
            closeIdentifier: closeIdentifier,
            onClose: onClose
        ) {
            EmptyView()
        }
    }
}

/// Compact left-aligned glyph tile + title + optional amber count used by
/// `RightPanelHeader` for board pages, history, and threads.
struct RightPanelTitleLabel: View {
    let title: String
    var symbol: String? = nil
    var tint: Color = Theme.textMuted
    var accentGlyphBackground = false
    var badgeCount = 0

    var body: some View {
        HStack(spacing: 8) {
            if let symbol {
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(accentGlyphBackground ? tint.opacity(0.14) : Theme.text.opacity(0.06))
                    .frame(width: 24, height: 24)
                    .overlay {
                        Image(systemName: symbol)
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(tint)
                    }
                    .accessibilityHidden(true)
            }
            if !title.isEmpty {
                Text(title)
                    .font(Theme.sans(14, weight: .semibold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .accessibilityAddTraits(.isHeader)
            }
            if badgeCount > 0 {
                Text("\(badgeCount)")
                    .font(Theme.sans(12, weight: .semibold))
                    .foregroundStyle(Theme.warning)
                    .monospacedDigit()
            }
        }
    }
}

/// Frameless 30×30 compact icon button for `RightPanelHeader` — no competing
/// glass pill so Duo's right Vertical Bar remains the clear glass control rail.
struct RightPanelIconButton: View {
    let symbol: String
    let label: String
    var role: ButtonRole? = nil
    var tint: Color? = nil
    var identifier: String? = nil
    var disabled = false
    var size: CGFloat = 30
    var symbolSize: CGFloat = 14
    let action: () -> Void

    var body: some View {
        Button(role: role, action: action) {
            Image(systemName: symbol)
                .font(.system(size: symbolSize, weight: .medium))
                .foregroundStyle(iconColor)
                .frame(width: size, height: size)
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .disabled(disabled)
        .accessibilityLabel(label)
        .modifier(RightPanelOptionalIdentifier(identifier: identifier))
    }

    private var iconColor: Color {
        if disabled { return Theme.textFaint }
        if let tint { return tint }
        return role == .destructive ? Theme.danger.opacity(0.85) : Theme.textMuted
    }
}

/// Compact frameless `NavigationLink` icon button matching `RightPanelIconButton`.
struct RightPanelNavIconLink<Value: Hashable>: View {
    let value: Value
    let symbol: String
    let label: String
    var hint: String? = nil
    var identifier: String? = nil

    var body: some View {
        NavigationLink(value: value) {
            Image(systemName: symbol)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 30, height: 30)
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityLabel(label)
        .modifier(RightPanelOptionalHint(hint: hint))
        .modifier(RightPanelOptionalIdentifier(identifier: identifier))
    }
}

/// Compact frameless text button for `RightPanelHeader` (e.g. "Edit", "Open as Chat").
struct RightPanelTextButton: View {
    let title: String
    var busy = false
    var disabled = false
    var identifier: String? = nil
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Group {
                if busy {
                    ProgressView().controlSize(.small)
                } else {
                    Text(title)
                        .font(Theme.sans(13, weight: .medium))
                        .foregroundStyle(disabled ? Theme.textFaint : Theme.textMuted)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .disabled(disabled || busy)
        .modifier(RightPanelOptionalIdentifier(identifier: identifier))
    }
}

/// Compact frameless menu button matching `RightPanelIconButton`.
struct RightPanelMenuButton<MenuContent: View>: View {
    let label: String
    var symbol = "ellipsis"
    var identifier: String? = nil
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        Menu {
            menuContent
        } label: {
            Image(systemName: symbol)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 30, height: 30)
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityLabel(label)
        .modifier(RightPanelOptionalIdentifier(identifier: identifier))
    }
}

private struct RightPanelOptionalCancelShortcut: ViewModifier {
    @Environment(\.rightPanelInteractivityGate) private var gate
    @Environment(\.rightPanelInteractive) private var fallbackInteractive

    private var enabled: Bool {
        gate?.isInteractive ?? fallbackInteractive
    }

    func body(content: Content) -> some View {
        if enabled {
            content.keyboardShortcut(.cancelAction)
        } else {
            content
        }
    }
}

private struct RightPanelOptionalIdentifier: ViewModifier {
    let identifier: String?

    func body(content: Content) -> some View {
        if let identifier, !identifier.isEmpty {
            content.accessibilityIdentifier(identifier)
        } else {
            content
        }
    }
}

private struct RightPanelOptionalHint: ViewModifier {
    let hint: String?

    func body(content: Content) -> some View {
        if let hint, !hint.isEmpty {
            content.accessibilityHint(hint)
        } else {
            content
        }
    }
}

extension View {
    /// Wraps fallback/empty states (e.g. "Work gone", "Routine deleted") in
    /// `RightPanelHeader` when hosted in the tablet/Duo glass panel so the
    /// header and Close button never disappear on missing items.
    func rightPanelFallbackChrome(title: String, symbol: String) -> some View {
        modifier(RightPanelFallbackChromeModifier(title: title, symbol: symbol))
    }
}

private struct RightPanelFallbackChromeModifier: ViewModifier {
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelClose) private var rightPanelClose
    @Environment(\.rightPanelIsSubpage) private var isSubpage
    @Environment(\.dismiss) private var dismiss
    let title: String
    let symbol: String

    func body(content: Content) -> some View {
        if hostedInGlassPanel {
            VStack(spacing: 0) {
                RightPanelHeader(
                    title: title,
                    symbol: symbol,
                    showBack: isSubpage,
                    onBack: isSubpage ? { dismiss() } : nil,
                    closeIdentifier: "board-close",
                    onClose: rightPanelClose.map { action in { action() } })
                content
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .containerBackground(.clear, for: .navigation)
            .toolbar(.hidden, for: .navigationBar)
        } else {
            content
                .background(Theme.surface.ignoresSafeArea())
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
        }
    }
}
