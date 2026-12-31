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

/// Request from the Right Detail Panel (such as History Search) to scroll the
/// center canvas chat to a specific entry in the current topic.
struct PendingTranscriptReveal: Equatable, Hashable, Sendable {
    let chatId: String
    let entryId: String
    let token: Int
}

/// Full-screen artifact presentation expanded from the tablet/Duo Right Detail
/// Panel, preserving live revision tracking (`ArtifactShelf`) and view state
/// across expand/collapse transitions.
struct FullscreenArtifactSession: Identifiable {
    let id: UUID
    let page: ArtifactPage
    let shelf: ArtifactShelf?
    let initialState: ArtifactViewerState
    let canCollapseToRightPanel: Bool
}

/// Dedicated scroll-offset carrier for the left sidebar's ambient Liquid Glass
/// light field. Held as `@ObservationIgnored` on `TabletShellController` so
/// center-canvas scroll updates invalidate ONLY `SidebarAmbientBackdrop` and
/// never re-render the shell, sidebar lists, or transcript.
@MainActor
@Observable
final class CanvasScrollAmbientModel {
    private(set) var scrollY: CGFloat = 0

    /// Updates `scrollY`, ignoring non-finite values and sub-0.5pt jitter.
    func update(scrollY next: CGFloat) {
        guard next.isFinite else { return }
        guard abs(next - scrollY) >= 0.5 else { return }
        scrollY = next
    }

    func reset() {
        guard scrollY != 0 else { return }
        scrollY = 0
    }
}

/// Pure geometry metrics for `TabletShellView`'s non-reflowing 3-zone layout.
/// Resolves each zone's target width and GPU translation offsets so the center
/// canvas lays out ONCE at its resting width instead of re-wrapping TextKit
/// rows across 20 intermediate widths during panel open/close animations.
struct TabletShellLayoutMetrics: Equatable, Sendable {
    let containerWidth: CGFloat
    let containerHeight: CGFloat
    let leftWidth: CGFloat
    let rightWidth: CGFloat
    let leftInset: CGFloat
    let rightTrailingInset: CGFloat
    let canvasWidth: CGFloat
    let canvasOffsetX: CGFloat
    /// Horizontal offset from the shell container's center to the resting center
    /// of the center canvas: `(dockedLeftSlot - dockedRightSlot) / 2`.
    /// Center-anchoring the canvas keeps its resting frame at
    /// `[dockedLeftSlot .. containerWidth - dockedRightSlot]` while gliding
    /// smoothly without jumping offscreen or bleeding behind Duo's Vertical Bar
    /// when `canvasWidth` snaps on panel toggles.
    let canvasCenterShift: CGFloat
    let leftOffsetX: CGFloat
    /// Horizontal GPU translation for the persistent Right Detail Panel: `0`
    /// when visible at its trailing inset, or pushed cleanly past the trailing
    /// clip edge when hidden.
    let rightOffsetX: CGFloat
    let isLeftDocked: Bool
    let isLeftVisible: Bool
    let isLeftDrawer: Bool
    let isRightDocked: Bool
    let isRightVisible: Bool
    let isRightDrawer: Bool
    let showsScrim: Bool

    /// 1pt trailing clearance on iPhone Duo when the right panel is not docked
    /// beside the canvas, keeping the canvas's trailing edge strictly inside
    /// `containerWidth` so UIKit never transiently attaches Duo's 84pt Vertical
    /// Bar safe area. Staying constant across `.portraitOverlay` drawer toggles
    /// avoids a needless 1pt width reflow.
    func railClearance(hasVerticalRail: Bool) -> CGFloat {
        (hasVerticalRail && !isRightDocked) ? 1 : 0
    }

    static func resolve(
        containerSize: CGSize,
        layout: AdaptiveShellState,
        hasRightPanelContent: Bool,
        hasVerticalRail: Bool,
        leadingOcclusion: CGFloat = 0
    ) -> TabletShellLayoutMetrics {
        let width = max(0, containerSize.width)
        let height = max(0, containerSize.height)
        let inset = TabletGlassPanelStyle.outerInset
        let gap = TabletGlassPanelStyle.canvasGap
        let rightCanvasGap = hasVerticalRail ? TabletGlassPanelStyle.duoRightCanvasGap : gap
        let rightTrailingInset = TabletGlassPanelStyle.rightPanelTrailingInset(hasVerticalRail: hasVerticalRail)
        let leftWidth = layout.leftSidebarWidth
        let rightWidth = TabletGlassPanelStyle.rightPanelWidth(for: layout.tier, hasVerticalRail: hasVerticalRail)

        let isLeftDocked = layout.leftPresentation == .docked
        let isLeftDrawer = layout.leftPresentation == .drawer
        let isLeftVisible = isLeftDocked || isLeftDrawer

        let isRightDocked = layout.rightPresentation == .docked && hasRightPanelContent
        let isRightDrawer = layout.rightPresentation == .drawer && hasRightPanelContent
        let isRightVisible = isRightDocked || isRightDrawer

        let dockedLeftSlot = isLeftDocked ? (inset + leftWidth + gap) : 0
        let dockedRightSlot = isRightDocked ? (rightCanvasGap + rightWidth + rightTrailingInset) : 0
        let canvasWidth = max(0, width - dockedLeftSlot - dockedRightSlot)
        let canvasCenterShift = (dockedLeftSlot - dockedRightSlot) / 2
        // Keep offscreen panels far enough past the viewport edge to clear the
        // 14pt elevation shadow spread (~28pt) even before opacity culling runs.
        let offscreenMargin: CGFloat = 44
        let leftOffsetX = isLeftVisible ? inset : -(leftWidth + inset + max(0, leadingOcclusion) + offscreenMargin)
        let rightOffsetX = isRightVisible ? 0 : (rightWidth + rightTrailingInset + offscreenMargin)

        return TabletShellLayoutMetrics(
            containerWidth: width,
            containerHeight: height,
            leftWidth: leftWidth,
            rightWidth: rightWidth,
            leftInset: inset,
            rightTrailingInset: rightTrailingInset,
            canvasWidth: canvasWidth,
            canvasOffsetX: dockedLeftSlot,
            canvasCenterShift: canvasCenterShift,
            leftOffsetX: leftOffsetX,
            rightOffsetX: rightOffsetX,
            isLeftDocked: isLeftDocked,
            isLeftVisible: isLeftVisible,
            isLeftDrawer: isLeftDrawer,
            isRightDocked: isRightDocked,
            isRightVisible: isRightVisible,
            isRightDrawer: isRightDrawer,
            showsScrim: isLeftDrawer || isRightDrawer)
    }
}

/// Shared observable controller for the tablet shell, exposed through SwiftUI
/// environment (`\.tabletShell`) so sidebars, canvas headers, and right-detail
/// hosts coordinate cleanly across Steps 1–3.
///
/// Publishes granular layout properties (`tier`, `isRightPanelOpen`,
/// `leftPresentation`, `rightPresentation`, `showsSidebarToggle`, `showsScrim`)
/// instead of a single monolithic `state` value so toggling one panel only
/// invalidates the views that depend on the field that actually changed.
@MainActor
@Observable
final class TabletShellController {
    @ObservationIgnored private var _state: AdaptiveShellState
    @ObservationIgnored private(set) var usableWidth: CGFloat

    private(set) var tier: AdaptiveShellTier
    private(set) var isRightPanelOpen: Bool
    private(set) var leftPresentation: ShellPanelPresentation
    private(set) var rightPresentation: ShellPanelPresentation
    private(set) var isLeftSidebarAutoTucked: Bool
    private(set) var showsScrim: Bool
    private(set) var showsSidebarToggle: Bool

    /// Active item presented in the Right Detail Panel outside the session's
    /// own `DetailInspector` (board pages, history search, workspace-started
    /// live sessions, read-only threads, or rendered HTML/SVG artifacts).
    private(set) var rightDetailTarget: RightDetailTarget?
    /// Live revision shelf backing an artifact open in the Right Detail Panel.
    @ObservationIgnored weak var rightArtifactShelf: ArtifactShelf?
    /// Latest viewer state (Preview/Source, SVG backdrop, line wrap) of the
    /// artifact open in the Right Detail Panel so expanding to full screen
    /// preserves it seamlessly.
    @ObservationIgnored private(set) var rightArtifactState = ArtifactViewerState()
    /// Artifact expanded from the Right Detail Panel to full screen.
    private(set) var fullscreenArtifact: FullscreenArtifactSession?
    /// Most recently opened right-panel detail target per workspace so toggling
    /// the right panel back open from the canvas header restores it.
    @ObservationIgnored private(set) var lastWorkspaceTargetByBot: [String: RightDetailTarget] = [:]
    /// Latest history-search reveal request targeting a center canvas chat.
    private(set) var pendingReveal: PendingTranscriptReveal?
    @ObservationIgnored private var nextRevealToken = 0
    /// Isolated scroll tracker driving `SidebarAmbientBackdrop` without adding
    /// observation dependencies on `TabletShellController`.
    @ObservationIgnored let ambientScroll = CanvasScrollAmbientModel()

    /// Notified when the shell itself dismisses an open right panel (for example
    /// tapping the scrim or opening the left drawer in `.portraitOverlay`).
    @ObservationIgnored var onRightPanelClosed: (() -> Void)?
    /// Opens a primary route in the center canvas (switching sidebar context as
    /// needed when regular sessions, projects, or other workspaces are opened
    /// from links or the right panel).
    @ObservationIgnored var onOpenRoute: ((Route) -> Void)?
    /// Notified synchronously just before a panel presentation change commits,
    /// allowing `TabletShellView` to pause decorative spinners before frame 0
    /// renders instead of waiting for `.onChange`.
    @ObservationIgnored var onWillChangePanelPresentation:
        ((_ old: AdaptiveShellState, _ next: AdaptiveShellState) -> Void)?

    init(usableWidth: CGFloat = 0) {
        let initial = AdaptiveShellState(usableWidth: usableWidth)
        self.usableWidth = usableWidth
        self._state = initial
        self.tier = initial.tier
        self.isRightPanelOpen = initial.isRightPanelOpen
        self.leftPresentation = initial.leftPresentation
        self.rightPresentation = initial.rightPresentation
        self.isLeftSidebarAutoTucked = initial.isLeftSidebarAutoTucked
        self.showsScrim = initial.showsScrim
        self.showsSidebarToggle = initial.showsSidebarToggle
    }

    /// Snapshot of the current shell state (observes the granular presentation
    /// fields so layout containers react whenever any panel presentation changes).
    var state: AdaptiveShellState {
        _ = tier
        _ = leftPresentation
        _ = rightPresentation
        _ = isRightPanelOpen
        return _state
    }

    var isLeftSidebarVisible: Bool { leftPresentation != .hidden }
    var isLeftSidebarDocked: Bool { leftPresentation == .docked }
    var isLeftSidebarDrawer: Bool { leftPresentation == .drawer }
    var isRightPanelVisible: Bool { rightPresentation != .hidden }
    var isRightPanelDocked: Bool { rightPresentation == .docked }
    var isRightPanelDrawer: Bool { rightPresentation == .drawer }
    var leftSidebarWidth: CGFloat { tier.leftSidebarWidth }
    var rightPanelWidth: CGFloat { tier.rightPanelWidth }

    /// Computes layout for `liveTier` synchronously so the first frame after a
    /// geometry update never flashes a stale tier.
    func effectiveState(for liveTier: AdaptiveShellTier) -> AdaptiveShellState {
        let current = state
        guard current.tier != liveTier else { return current }
        var copy = current
        copy.update(tier: liveTier)
        return copy
    }

    func update(usableWidth width: CGFloat) {
        if usableWidth != width {
            usableWidth = width
        }
        mutateState { $0.update(usableWidth: width) }
    }

    func update(tier newTier: AdaptiveShellTier) {
        mutateState { $0.update(tier: newTier) }
    }

    func toggleLeftSidebar() {
        let wasRightOpen = _state.isRightPanelOpen
        mutateState { $0.toggleLeftSidebar() }
        if wasRightOpen, !_state.isRightPanelOpen {
            rightDetailTarget = nil
            rightArtifactShelf = nil
            onRightPanelClosed?()
        }
    }

    func openLeftSidebar() {
        let wasRightOpen = _state.isRightPanelOpen
        mutateState { $0.openLeftSidebar() }
        if wasRightOpen, !_state.isRightPanelOpen {
            rightDetailTarget = nil
            rightArtifactShelf = nil
            onRightPanelClosed?()
        }
    }

    func closeLeftDrawer() {
        mutateState { $0.closeLeftDrawer() }
    }

    func setRightPanelOpen(_ open: Bool) {
        let wasOpen = _state.isRightPanelOpen
        mutateState { $0.setRightPanelOpen(open) }
        if wasOpen, !_state.isRightPanelOpen {
            rightDetailTarget = nil
            rightArtifactShelf = nil
            onRightPanelClosed?()
        }
    }

    func toggleRightPanel() {
        setRightPanelOpen(!_state.isRightPanelOpen)
    }

    /// Opens `target` in the Right Detail Panel, replacing any currently shown
    /// item and dismissing a slide-over left drawer if open.
    func openRightDetail(_ target: RightDetailTarget) {
        if rightDetailTarget != target {
            rightDetailTarget = target
        }
        if !target.isArtifact {
            rightArtifactShelf = nil
        }
        switch target {
        case .botPage(_, .overview), .artifact:
            // `BotOverviewPage` is phone-only and artifacts are session-local;
            // neither should overwrite the workspace's remembered reopen target.
            break
        default:
            lastWorkspaceTargetByBot[target.botId] = target
        }
        mutateState { $0.setRightPanelOpen(true) }
    }

    /// Opens an HTML/SVG artifact in the Right Detail Panel beside the chat,
    /// preserving live `ArtifactShelf` revision updates without overwriting
    /// `lastWorkspaceTargetByBot`.
    func openArtifact(
        _ page: ArtifactPage,
        shelf: ArtifactShelf? = nil,
        initialState: ArtifactViewerState? = nil
    ) {
        rightArtifactShelf = shelf
        rightArtifactState = initialState ?? ArtifactViewerState(showsSource: page.showsSource)
        openRightDetail(.artifact(page))
    }

    /// Records live presentation state for the currently hosted right-panel artifact.
    func updateRightArtifactState(_ state: ArtifactViewerState) {
        rightArtifactState = state
    }

    /// Seamlessly promotes the right-panel artifact to full-screen mode while
    /// retaining its `ArtifactShelf` and viewer state, closing the split panel
    /// underneath so dismissing full screen returns cleanly to the chat.
    func expandArtifactToFullscreen(page: ArtifactPage, state: ArtifactViewerState) {
        let shelf = rightArtifactShelf
        rightArtifactState = state
        fullscreenArtifact = FullscreenArtifactSession(
            id: page.id,
            page: page,
            shelf: shelf,
            initialState: state,
            canCollapseToRightPanel: tier.isTabletShell)
        closeRightDetail()
    }

    /// Returns a full-screen expanded artifact back to the Right Detail Panel
    /// with its latest viewer state and `ArtifactShelf` intact.
    func collapseFullscreenArtifact(page: ArtifactPage, state: ArtifactViewerState) {
        let shelf = fullscreenArtifact?.shelf
        fullscreenArtifact = nil
        openArtifact(page, shelf: shelf, initialState: state)
    }

    /// Dismisses the expanded full-screen artifact completely.
    func dismissFullscreenArtifact() {
        if fullscreenArtifact != nil {
            fullscreenArtifact = nil
        }
    }

    /// Resolves which right-panel item to reopen for `botId` when the user
    /// toggles the Right Detail Panel open from the canvas header: returns the
    /// last opened detail target for this workspace, falling back to `.needsYou`
    /// when items need attention else `.activity` (never `BotOverviewPage` or
    /// an artifact).
    func reopenTarget(for botId: String, needsCount: Int) -> RightDetailTarget {
        Self.reopenTarget(
            for: botId,
            lastTarget: lastWorkspaceTargetByBot[botId],
            needsCount: needsCount)
    }

    static func reopenTarget(
        for botId: String,
        lastTarget: RightDetailTarget?,
        needsCount: Int
    ) -> RightDetailTarget {
        if let lastTarget, lastTarget.botId == botId {
            switch lastTarget {
            case .botPage(_, .overview), .artifact:
                break
            default:
                return lastTarget
            }
        }
        return .botPage(botId: botId, page: needsCount > 0 ? .needsYou : .activity)
    }

    /// Requests that the center canvas session for `chatId` scroll to and
    /// highlight `entryId` (used when picking a current-topic hit in History Search).
    func revealTranscriptEntry(_ entryId: String, in chatId: String) {
        nextRevealToken += 1
        pendingReveal = PendingTranscriptReveal(
            chatId: chatId,
            entryId: entryId,
            token: nextRevealToken)
    }

    /// Toggles `target` in the Right Detail Panel: tapping the already-open
    /// item closes the panel; tapping another item replaces it directly.
    func toggleRightDetail(_ target: RightDetailTarget) {
        if rightDetailTarget == target, _state.isRightPanelOpen {
            closeRightDetail()
        } else {
            openRightDetail(target)
        }
    }

    /// Clears `rightDetailTarget` and closes the Right Detail Panel.
    func closeRightDetail() {
        if rightDetailTarget != nil {
            rightDetailTarget = nil
        }
        rightArtifactShelf = nil
        if _state.isRightPanelOpen {
            setRightPanelOpen(false)
        }
    }

    /// Clears `rightDetailTarget` without changing `isRightPanelOpen` (used
    /// when another right-panel owner such as `DetailInspector` takes over, or
    /// after the shell already closed the panel).
    func clearRightDetail() {
        if rightDetailTarget != nil {
            rightDetailTarget = nil
        }
        rightArtifactShelf = nil
    }

    func dismissDrawers() {
        var closedRight = false
        mutateState { closedRight = $0.dismissDrawers() }
        if closedRight {
            rightDetailTarget = nil
            rightArtifactShelf = nil
            onRightPanelClosed?()
        }
    }

    private func mutateState(_ body: (inout AdaptiveShellState) -> Void) {
        var next = _state
        body(&next)
        guard next != _state else { return }
        let old = _state
        if old.leftPresentation != next.leftPresentation
            || old.rightPresentation != next.rightPresentation
        {
            onWillChangePanelPresentation?(old, next)
        }
        _state = next
        if tier != next.tier { tier = next.tier }
        if isRightPanelOpen != next.isRightPanelOpen { isRightPanelOpen = next.isRightPanelOpen }
        if leftPresentation != next.leftPresentation { leftPresentation = next.leftPresentation }
        if rightPresentation != next.rightPresentation { rightPresentation = next.rightPresentation }
        if isLeftSidebarAutoTucked != next.isLeftSidebarAutoTucked {
            isLeftSidebarAutoTucked = next.isLeftSidebarAutoTucked
        }
        if showsScrim != next.showsScrim { showsScrim = next.showsScrim }
        if showsSidebarToggle != next.showsSidebarToggle { showsSidebarToggle = next.showsSidebarToggle }
    }
}

extension EnvironmentValues {
    /// Active tablet shell controller; nil on `.compactStack` and standalone
    /// session windows.
    @Entry var tabletShell: TabletShellController? = nil
    /// Current width-derived shell tier (`AdaptiveShellTier.compactStack` by default).
    @Entry var adaptiveShellTier: AdaptiveShellTier = .compactStack
}
