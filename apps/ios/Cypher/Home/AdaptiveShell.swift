// Width-based 4-tier adaptive shell layout engine for iPhone, iPhone Duo, and
// iPad. Computes layout tiers from actual usable container width (not
// horizontalSizeClass alone) and deterministically manages docked vs slide-over
// drawer presentation for the left sidebar and right detail panel.

import SwiftUI

/// The four width-driven shell tiers across iPhone, iPhone Duo, and iPad.
enum AdaptiveShellTier: String, CaseIterable, Equatable, Hashable, Sendable {
    /// `< 520pt`: iPhone and Duo folded outer (`466pt`). Keeps the single-column
    /// `NavigationStack` mobile shell.
    case compactStack
    /// `520..<740pt`: Duo unfolded portrait (`669pt`). Full-width main canvas
    /// with slide-over left and right drawers over a dimmed scrim.
    case portraitOverlay
    /// `740..<1060pt`: Duo unfolded landscape (`~883pt`), iPad mini, and iPad
    /// portrait. Resting shows docked left sidebar + canvas; opening the right
    /// panel auto-tucks the left sidebar so canvas + right sit side by side.
    case twoColumn
    /// `>= 1060pt`: iPad 11"/13" landscape. Docked left sidebar + canvas +
    /// docked right detail panel simultaneously.
    case threeColumn

    static let portraitOverlayMinWidth: CGFloat = 520
    static let twoColumnMinWidth: CGFloat = 740
    static let threeColumnMinWidth: CGFloat = 1_060

    static let dockedLeftWidth: CGFloat = 286
    static let dockedRightWidth: CGFloat = 368
    static let portraitLeftDrawerWidth: CGFloat = 296
    static let portraitRightDrawerWidth: CGFloat = 372

    init(usableWidth: CGFloat) {
        if usableWidth >= Self.threeColumnMinWidth {
            self = .threeColumn
        } else if usableWidth >= Self.twoColumnMinWidth {
            self = .twoColumn
        } else if usableWidth >= Self.portraitOverlayMinWidth {
            self = .portraitOverlay
        } else {
            self = .compactStack
        }
    }

    /// True on `.portraitOverlay`, `.twoColumn`, and `.threeColumn`.
    var isTabletShell: Bool { self != .compactStack }

    /// Left sidebar width in points for this tier (`0` on `.compactStack`).
    var leftSidebarWidth: CGFloat {
        switch self {
        case .compactStack: 0
        case .portraitOverlay: Self.portraitLeftDrawerWidth
        case .twoColumn, .threeColumn: Self.dockedLeftWidth
        }
    }

    /// Right detail panel width in points for this tier (`0` on `.compactStack`).
    var rightPanelWidth: CGFloat {
        switch self {
        case .compactStack: 0
        case .portraitOverlay: Self.portraitRightDrawerWidth
        case .twoColumn, .threeColumn: Self.dockedRightWidth
        }
    }

    /// Whether the left sidebar docks beside the canvas at rest.
    var docksLeftSidebar: Bool {
        self == .twoColumn || self == .threeColumn
    }

    /// Whether the right detail panel docks beside the canvas when open.
    var docksRightPanel: Bool {
        self == .twoColumn || self == .threeColumn
    }

    /// Whether both docked panels can sit beside the canvas at the same time.
    var allowsSimultaneousDockedPanels: Bool {
        self == .threeColumn
    }
}

/// How an edge panel (left sidebar or right detail panel) is currently presented.
enum ShellPanelPresentation: Equatable, Hashable, Sendable {
    case hidden
    case docked
    case drawer
}

/// Pure, deterministic state machine for the 3-zone tablet shell.
struct AdaptiveShellState: Equatable, Sendable {
    private(set) var tier: AdaptiveShellTier
    private(set) var isRightPanelOpen: Bool
    /// Whether the user manually collapsed the docked left sidebar.
    private(set) var isLeftSidebarCollapsed: Bool
    /// Whether the left sidebar is open as a slide-over drawer over a scrim.
    private(set) var isLeftDrawerOpen: Bool

    init(
        usableWidth: CGFloat = 0,
        isRightPanelOpen: Bool = false,
        isLeftSidebarCollapsed: Bool = false,
        isLeftDrawerOpen: Bool = false
    ) {
        self.tier = AdaptiveShellTier(usableWidth: usableWidth)
        self.isRightPanelOpen = isRightPanelOpen
        self.isLeftSidebarCollapsed = isLeftSidebarCollapsed
        self.isLeftDrawerOpen = isLeftDrawerOpen
        normalizeForCurrentTier()
    }

    init(
        tier: AdaptiveShellTier,
        isRightPanelOpen: Bool = false,
        isLeftSidebarCollapsed: Bool = false,
        isLeftDrawerOpen: Bool = false
    ) {
        self.tier = tier
        self.isRightPanelOpen = isRightPanelOpen
        self.isLeftSidebarCollapsed = isLeftSidebarCollapsed
        self.isLeftDrawerOpen = isLeftDrawerOpen
        normalizeForCurrentTier()
    }

    /// True in `.twoColumn` while an open right panel has auto-tucked the left
    /// sidebar so the center canvas and right panel sit side by side.
    var isLeftSidebarAutoTucked: Bool {
        tier == .twoColumn && isRightPanelOpen
    }

    var leftPresentation: ShellPanelPresentation {
        switch tier {
        case .compactStack:
            return .hidden
        case .portraitOverlay:
            return isLeftDrawerOpen ? .drawer : .hidden
        case .twoColumn:
            if isRightPanelOpen {
                return isLeftDrawerOpen ? .drawer : .hidden
            }
            return isLeftSidebarCollapsed ? .hidden : .docked
        case .threeColumn:
            return isLeftSidebarCollapsed ? .hidden : .docked
        }
    }

    var rightPresentation: ShellPanelPresentation {
        guard isRightPanelOpen else { return .hidden }
        switch tier {
        case .compactStack:
            return .hidden
        case .portraitOverlay:
            return .drawer
        case .twoColumn, .threeColumn:
            return .docked
        }
    }

    var isLeftSidebarVisible: Bool { leftPresentation != .hidden }
    var isLeftSidebarDocked: Bool { leftPresentation == .docked }
    var isLeftSidebarDrawer: Bool { leftPresentation == .drawer }
    var isRightPanelVisible: Bool { rightPresentation != .hidden }
    var isRightPanelDocked: Bool { rightPresentation == .docked }
    var isRightPanelDrawer: Bool { rightPresentation == .drawer }
    var showsScrim: Bool { leftPresentation == .drawer || rightPresentation == .drawer }

    /// True on tablet tiers when the left sidebar is not docked beside the canvas.
    var showsSidebarToggle: Bool {
        tier.isTabletShell && leftPresentation != .docked
    }

    var leftSidebarWidth: CGFloat { tier.leftSidebarWidth }
    var rightPanelWidth: CGFloat { tier.rightPanelWidth }

    mutating func update(usableWidth: CGFloat) {
        update(tier: AdaptiveShellTier(usableWidth: usableWidth))
    }

    mutating func update(tier newTier: AdaptiveShellTier) {
        guard newTier != tier else { return }
        let hadLeftDrawer = isLeftDrawerOpen
        tier = newTier
        switch newTier {
        case .compactStack:
            isLeftDrawerOpen = false
        case .portraitOverlay:
            // Preserve an open right panel across resize; avoid overlapping drawers.
            if isRightPanelOpen {
                isLeftDrawerOpen = false
            }
        case .twoColumn:
            if !isRightPanelOpen {
                if hadLeftDrawer {
                    isLeftSidebarCollapsed = false
                }
                isLeftDrawerOpen = false
            }
        case .threeColumn:
            if hadLeftDrawer {
                isLeftSidebarCollapsed = false
            }
            isLeftDrawerOpen = false
        }
        normalizeForCurrentTier()
    }

    /// Toggles the left sidebar: collapses/restores when docked, or opens/closes
    /// the slide-over drawer in `.portraitOverlay` and tucked `.twoColumn`.
    mutating func toggleLeftSidebar() {
        switch tier {
        case .compactStack:
            break
        case .portraitOverlay:
            if isLeftDrawerOpen {
                isLeftDrawerOpen = false
            } else {
                isRightPanelOpen = false
                isLeftDrawerOpen = true
            }
        case .twoColumn:
            if isRightPanelOpen {
                isLeftDrawerOpen.toggle()
            } else {
                isLeftDrawerOpen = false
                isLeftSidebarCollapsed.toggle()
            }
        case .threeColumn:
            isLeftDrawerOpen = false
            isLeftSidebarCollapsed.toggle()
        }
    }

    /// Ensures the left sidebar is visible (docked if space permits, else as a
    /// slide-over drawer).
    mutating func openLeftSidebar() {
        switch tier {
        case .compactStack:
            break
        case .portraitOverlay:
            isRightPanelOpen = false
            isLeftDrawerOpen = true
        case .twoColumn:
            if isRightPanelOpen {
                isLeftDrawerOpen = true
            } else {
                isLeftDrawerOpen = false
                isLeftSidebarCollapsed = false
            }
        case .threeColumn:
            isLeftDrawerOpen = false
            isLeftSidebarCollapsed = false
        }
    }

    mutating func closeLeftDrawer() {
        isLeftDrawerOpen = false
    }

    mutating func setRightPanelOpen(_ open: Bool) {
        guard isRightPanelOpen != open || (open && isLeftDrawerOpen) else { return }
        isRightPanelOpen = open
        switch tier {
        case .compactStack:
            isLeftDrawerOpen = false
        case .portraitOverlay:
            if open {
                isLeftDrawerOpen = false
            }
        case .twoColumn:
            // Opening auto-tucks the docked left sidebar (preserving manual collapse
            // state); closing auto-restores it and drops any open left drawer.
            isLeftDrawerOpen = false
        case .threeColumn:
            isLeftDrawerOpen = false
        }
    }

    mutating func toggleRightPanel() {
        setRightPanelOpen(!isRightPanelOpen)
    }

    /// Dismisses any active slide-over drawer (e.g. scrim tap). Returns true
    /// when a right drawer was closed so the host can notify the right panel's
    /// owner.
    @discardableResult
    mutating func dismissDrawers() -> Bool {
        isLeftDrawerOpen = false
        if tier == .portraitOverlay, isRightPanelOpen {
            isRightPanelOpen = false
            return true
        }
        return false
    }

    private mutating func normalizeForCurrentTier() {
        switch tier {
        case .compactStack:
            isLeftDrawerOpen = false
        case .portraitOverlay:
            if isRightPanelOpen {
                isLeftDrawerOpen = false
            }
        case .twoColumn:
            if !isRightPanelOpen {
                isLeftDrawerOpen = false
            }
        case .threeColumn:
            isLeftDrawerOpen = false
        }
    }
}

/// Shared observable controller for the tablet shell, exposed through SwiftUI
/// environment (`\.tabletShell`) so sidebars, canvas headers, and right-detail
/// hosts coordinate cleanly across Steps 1–3.
@MainActor
@Observable
final class TabletShellController {
    private(set) var state: AdaptiveShellState
    private(set) var usableWidth: CGFloat
    /// Active item presented in the Right Detail Panel outside the session's
    /// own `DetailInspector` (board pages, workspace-started live sessions,
    /// read-only threads). Bridged here for Step 2 and Step 3's unified host.
    private(set) var rightDetailTarget: RightDetailTarget?

    /// Notified when the shell itself dismisses an open right panel (for example
    /// tapping the scrim or opening the left drawer in `.portraitOverlay`).
    @ObservationIgnored var onRightPanelClosed: (() -> Void)?

    init(usableWidth: CGFloat = 0) {
        self.usableWidth = usableWidth
        self.state = AdaptiveShellState(usableWidth: usableWidth)
    }

    var tier: AdaptiveShellTier { state.tier }
    var isRightPanelOpen: Bool { state.isRightPanelOpen }
    var leftPresentation: ShellPanelPresentation { state.leftPresentation }
    var rightPresentation: ShellPanelPresentation { state.rightPresentation }
    var isLeftSidebarAutoTucked: Bool { state.isLeftSidebarAutoTucked }
    var isLeftSidebarVisible: Bool { state.isLeftSidebarVisible }
    var isLeftSidebarDocked: Bool { state.isLeftSidebarDocked }
    var isLeftSidebarDrawer: Bool { state.isLeftSidebarDrawer }
    var isRightPanelVisible: Bool { state.isRightPanelVisible }
    var isRightPanelDocked: Bool { state.isRightPanelDocked }
    var isRightPanelDrawer: Bool { state.isRightPanelDrawer }
    var showsScrim: Bool { state.showsScrim }
    var showsSidebarToggle: Bool { state.showsSidebarToggle }
    var leftSidebarWidth: CGFloat { state.leftSidebarWidth }
    var rightPanelWidth: CGFloat { state.rightPanelWidth }

    /// Computes layout for `liveTier` synchronously so the first frame after a
    /// geometry update never flashes a stale tier.
    func effectiveState(for liveTier: AdaptiveShellTier) -> AdaptiveShellState {
        guard state.tier != liveTier else { return state }
        var copy = state
        copy.update(tier: liveTier)
        return copy
    }

    func update(usableWidth width: CGFloat) {
        if usableWidth != width {
            usableWidth = width
        }
        state.update(usableWidth: width)
    }

    func update(tier newTier: AdaptiveShellTier) {
        state.update(tier: newTier)
    }

    func toggleLeftSidebar() {
        let wasRightOpen = state.isRightPanelOpen
        state.toggleLeftSidebar()
        if wasRightOpen, !state.isRightPanelOpen {
            rightDetailTarget = nil
            onRightPanelClosed?()
        }
    }

    func openLeftSidebar() {
        let wasRightOpen = state.isRightPanelOpen
        state.openLeftSidebar()
        if wasRightOpen, !state.isRightPanelOpen {
            rightDetailTarget = nil
            onRightPanelClosed?()
        }
    }

    func closeLeftDrawer() {
        state.closeLeftDrawer()
    }

    func setRightPanelOpen(_ open: Bool) {
        let wasOpen = state.isRightPanelOpen
        state.setRightPanelOpen(open)
        if wasOpen, !state.isRightPanelOpen {
            rightDetailTarget = nil
            onRightPanelClosed?()
        }
    }

    func toggleRightPanel() {
        setRightPanelOpen(!state.isRightPanelOpen)
    }

    /// Opens `target` in the Right Detail Panel, replacing any currently shown
    /// item and dismissing a slide-over left drawer if open.
    func openRightDetail(_ target: RightDetailTarget) {
        rightDetailTarget = target
        state.setRightPanelOpen(true)
    }

    /// Toggles `target` in the Right Detail Panel: tapping the already-open
    /// item closes the panel; tapping another item replaces it directly.
    func toggleRightDetail(_ target: RightDetailTarget) {
        if rightDetailTarget == target, state.isRightPanelOpen {
            closeRightDetail()
        } else {
            openRightDetail(target)
        }
    }

    /// Clears `rightDetailTarget` and closes the Right Detail Panel.
    func closeRightDetail() {
        rightDetailTarget = nil
        if state.isRightPanelOpen {
            setRightPanelOpen(false)
        }
    }

    /// Clears `rightDetailTarget` without changing `isRightPanelOpen` (used
    /// when another right-panel owner such as `DetailInspector` takes over, or
    /// after the shell already closed the panel).
    func clearRightDetail() {
        rightDetailTarget = nil
    }

    func dismissDrawers() {
        let closedRight = state.dismissDrawers()
        if closedRight {
            rightDetailTarget = nil
            onRightPanelClosed?()
        }
    }
}

extension EnvironmentValues {
    /// Active tablet shell controller; nil on `.compactStack` and standalone
    /// session windows.
    @Entry var tabletShell: TabletShellController? = nil
    /// Current width-derived shell tier (`AdaptiveShellTier.compactStack` by default).
    @Entry var adaptiveShellTier: AdaptiveShellTier = .compactStack
}
