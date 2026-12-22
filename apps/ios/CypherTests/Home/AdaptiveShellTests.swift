import XCTest
@testable import Cypher

final class AdaptiveShellTests: XCTestCase {
    // MARK: - Tier thresholds and width constants

    func testTierThresholdsAtExactBoundaries() {
        // Compact stack: < 520pt (iPhone and Duo folded outer 466pt)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 0), .compactStack)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 393), .compactStack)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 466), .compactStack)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 519.5), .compactStack)

        // Portrait overlay: 520..<740pt (Duo unfolded portrait 669pt)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 520), .portraitOverlay)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 669), .portraitOverlay)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 739.5), .portraitOverlay)

        // Two-column: 740..<1060pt (Duo unfolded landscape ~883pt, iPad mini, iPad portrait)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 740), .twoColumn)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 883), .twoColumn)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 1_059.5), .twoColumn)

        // Three-column: >= 1060pt (iPad 11"/13" landscape)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 1_060), .threeColumn)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 1_194), .threeColumn)
        XCTAssertEqual(AdaptiveShellTier(usableWidth: 1_366), .threeColumn)
    }

    func testColumnWidthConstantsPerTier() {
        XCTAssertFalse(AdaptiveShellTier.compactStack.isTabletShell)
        XCTAssertEqual(AdaptiveShellTier.compactStack.leftSidebarWidth, 0)
        XCTAssertEqual(AdaptiveShellTier.compactStack.rightPanelWidth, 0)

        XCTAssertTrue(AdaptiveShellTier.portraitOverlay.isTabletShell)
        XCTAssertEqual(AdaptiveShellTier.portraitOverlay.leftSidebarWidth, 296)
        XCTAssertEqual(AdaptiveShellTier.portraitOverlay.rightPanelWidth, 372)
        XCTAssertFalse(AdaptiveShellTier.portraitOverlay.docksLeftSidebar)
        XCTAssertFalse(AdaptiveShellTier.portraitOverlay.docksRightPanel)

        XCTAssertTrue(AdaptiveShellTier.twoColumn.isTabletShell)
        XCTAssertEqual(AdaptiveShellTier.twoColumn.leftSidebarWidth, 286)
        XCTAssertEqual(AdaptiveShellTier.twoColumn.rightPanelWidth, 368)
        XCTAssertTrue(AdaptiveShellTier.twoColumn.docksLeftSidebar)
        XCTAssertTrue(AdaptiveShellTier.twoColumn.docksRightPanel)
        XCTAssertFalse(AdaptiveShellTier.twoColumn.allowsSimultaneousDockedPanels)

        XCTAssertTrue(AdaptiveShellTier.threeColumn.isTabletShell)
        XCTAssertEqual(AdaptiveShellTier.threeColumn.leftSidebarWidth, 286)
        XCTAssertEqual(AdaptiveShellTier.threeColumn.rightPanelWidth, 368)
        XCTAssertTrue(AdaptiveShellTier.threeColumn.allowsSimultaneousDockedPanels)
    }

    // MARK: - Three-column simultaneous 3-pane layout

    func testThreeColumnSupportsAllThreePanesSimultaneously() {
        var state = AdaptiveShellState(usableWidth: 1_194)
        XCTAssertEqual(state.tier, .threeColumn)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.showsScrim)

        state.setRightPanelOpen(true)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertFalse(state.isLeftSidebarAutoTucked)
        XCTAssertFalse(state.showsScrim)

        // Manual left sidebar collapse still works while right panel is open.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertTrue(state.showsSidebarToggle)

        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .docked)

        state.setRightPanelOpen(false)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .hidden)
    }

    // MARK: - Two-column auto-tuck, auto-restore, and slide-over drawer

    func testTwoColumnAutoTucksAndRestoresLeftSidebar() {
        var state = AdaptiveShellState(usableWidth: 883)
        XCTAssertEqual(state.tier, .twoColumn)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.isLeftSidebarAutoTucked)
        XCTAssertFalse(state.showsScrim)

        // Opening right panel auto-tucks the left sidebar.
        state.setRightPanelOpen(true)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertTrue(state.isLeftSidebarAutoTucked)
        XCTAssertTrue(state.showsSidebarToggle)
        XCTAssertFalse(state.showsScrim)

        // Tapping sidebar toggle while tucked opens left sidebar as a slide-over drawer.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertTrue(state.showsScrim)

        // Tapping the scrim dismisses ONLY the left drawer, keeping the docked right panel open.
        let closedRight = state.dismissDrawers()
        XCTAssertFalse(closedRight)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertFalse(state.showsScrim)

        // Opening drawer again and closing via closeLeftDrawer.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        state.closeLeftDrawer()
        XCTAssertEqual(state.leftPresentation, .hidden)

        // Closing right panel auto-restores the docked left sidebar.
        state.setRightPanelOpen(false)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.isLeftSidebarAutoTucked)
        XCTAssertFalse(state.showsScrim)
    }

    func testTwoColumnClosingRightPanelWhileLeftDrawerOpenRestoresDockedSidebar() {
        var state = AdaptiveShellState(usableWidth: 883)
        state.setRightPanelOpen(true)
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        XCTAssertTrue(state.showsScrim)

        state.setRightPanelOpen(false)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.showsScrim)
    }

    func testTwoColumnManualSidebarCollapseWhenResting() {
        var state = AdaptiveShellState(usableWidth: 883)
        XCTAssertEqual(state.leftPresentation, .docked)

        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertTrue(state.showsSidebarToggle)
        XCTAssertFalse(state.showsScrim)

        // Manual collapse stays respected if right panel opens then closes.
        state.setRightPanelOpen(true)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)

        state.setRightPanelOpen(false)
        XCTAssertEqual(state.leftPresentation, .hidden)

        // Tapping sidebar toggle while resting brings it back docked.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .docked)
    }

    // MARK: - Portrait overlay mutual-exclusion drawers

    func testPortraitOverlayMutualExclusionAndScrimDismiss() {
        var state = AdaptiveShellState(usableWidth: 669)
        XCTAssertEqual(state.tier, .portraitOverlay)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertTrue(state.showsSidebarToggle)
        XCTAssertFalse(state.showsScrim)

        // Open left drawer.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertTrue(state.showsScrim)

        // Opening right panel closes left drawer.
        state.setRightPanelOpen(true)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .drawer)
        XCTAssertTrue(state.showsScrim)

        // Opening left drawer closes right drawer.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.isRightPanelOpen)
        XCTAssertTrue(state.showsScrim)

        // Scrim dismisses active left drawer.
        XCTAssertFalse(state.dismissDrawers())
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertFalse(state.showsScrim)

        // Scrim dismisses active right drawer and signals closure.
        state.setRightPanelOpen(true)
        XCTAssertEqual(state.rightPresentation, .drawer)
        XCTAssertTrue(state.dismissDrawers())
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.isRightPanelOpen)
        XCTAssertFalse(state.showsScrim)
    }

    // MARK: - Resize and rotation transitions

    func testResizeTransitionsPreserveOpenRightPanelState() {
        // Start in three-column with both panels docked.
        var state = AdaptiveShellState(usableWidth: 1_194)
        state.setRightPanelOpen(true)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .docked)

        // Shrink to two-column: left auto-tucks, right stays docked.
        state.update(usableWidth: 883)
        XCTAssertEqual(state.tier, .twoColumn)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertTrue(state.isRightPanelOpen)

        // Open left drawer while tucked, then rotate to portrait overlay:
        // right panel stays open as a drawer and left drawer closes to avoid overlap.
        state.toggleLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)
        state.update(usableWidth: 669)
        XCTAssertEqual(state.tier, .portraitOverlay)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .drawer)
        XCTAssertTrue(state.isRightPanelOpen)
        XCTAssertTrue(state.showsScrim)

        // Rotate back to two-column: right re-docks and scrim disappears.
        state.update(usableWidth: 883)
        XCTAssertEqual(state.tier, .twoColumn)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertFalse(state.showsScrim)

        // Expand back to three-column: both left and right are docked again.
        state.update(usableWidth: 1_194)
        XCTAssertEqual(state.tier, .threeColumn)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertEqual(state.rightPresentation, .docked)
        XCTAssertFalse(state.showsScrim)
    }

    func testResizeFromPortraitLeftDrawerToTwoColumnDocksSidebar() {
        var state = AdaptiveShellState(usableWidth: 669, isLeftSidebarCollapsed: true)
        state.openLeftSidebar()
        XCTAssertEqual(state.leftPresentation, .drawer)

        state.update(usableWidth: 883)
        XCTAssertEqual(state.tier, .twoColumn)
        XCTAssertEqual(state.leftPresentation, .docked)
        XCTAssertFalse(state.showsScrim)
    }

    func testResizeToCompactStackHidesAllPanelsAndScrim() {
        var state = AdaptiveShellState(usableWidth: 883)
        state.setRightPanelOpen(true)
        state.toggleLeftSidebar()
        XCTAssertTrue(state.showsScrim)

        state.update(usableWidth: 466)
        XCTAssertEqual(state.tier, .compactStack)
        XCTAssertEqual(state.leftPresentation, .hidden)
        XCTAssertEqual(state.rightPresentation, .hidden)
        XCTAssertFalse(state.showsScrim)
        XCTAssertFalse(state.showsSidebarToggle)
    }

    // MARK: - Controller & workspace selection resolution

    @MainActor
    func testControllerNotifiesWhenScrimOrMutualExclusionClosesRightPanel() {
        let controller = TabletShellController(usableWidth: 669)
        var closeCount = 0
        controller.onRightPanelClosed = { closeCount += 1 }

        controller.setRightPanelOpen(true)
        XCTAssertEqual(controller.rightPresentation, .drawer)
        XCTAssertEqual(closeCount, 0)

        // Scrim dismiss closes right drawer and invokes callback once.
        controller.dismissDrawers()
        XCTAssertFalse(controller.isRightPanelOpen)
        XCTAssertEqual(closeCount, 1)

        // Opening left drawer in portraitOverlay closes right drawer and invokes callback.
        controller.setRightPanelOpen(true)
        controller.toggleLeftSidebar()
        XCTAssertEqual(controller.leftPresentation, .drawer)
        XCTAssertFalse(controller.isRightPanelOpen)
        XCTAssertEqual(closeCount, 2)

        // Scrim dismiss of left drawer does NOT fire right-panel callback.
        controller.dismissDrawers()
        XCTAssertEqual(closeCount, 2)
    }

    func testResolvedWorkspaceIdPrefersCurrentThenPersistedThenFirst() {
        let bots = ["bot-atlas", "bot-scout"]
        XCTAssertEqual(
            HomeMode.resolvedWorkspaceId(pathRoot: .bot("bot-scout"), persistedId: "bot-atlas", botIds: bots),
            "bot-scout")
        XCTAssertEqual(
            HomeMode.resolvedWorkspaceId(pathRoot: .chat("c1"), persistedId: "bot-scout", botIds: bots),
            "bot-scout")
        XCTAssertEqual(
            HomeMode.resolvedWorkspaceId(pathRoot: nil, persistedId: "bot-deleted", botIds: bots),
            "bot-atlas")
        XCTAssertEqual(
            HomeMode.resolvedWorkspaceId(pathRoot: .bot("bot-deleted"), persistedId: "", botIds: bots),
            "bot-atlas")
        XCTAssertNil(
            HomeMode.resolvedWorkspaceId(pathRoot: nil, persistedId: "bot-atlas", botIds: []))
    }

    @MainActor
    func testRightDetailBridgeToggleReplaceAndDismissal() {
        let controller = TabletShellController(usableWidth: 883)
        let work = RightDetailTarget.botPage(botId: "bot-atlas", page: .workItem("w1"))
        let routine = RightDetailTarget.botPage(botId: "bot-atlas", page: .routine("r1"))

        // Opening first item sets target and docks right panel (auto-tucking left in twoColumn).
        controller.toggleRightDetail(work)
        XCTAssertEqual(controller.rightDetailTarget, work)
        XCTAssertTrue(controller.isRightPanelOpen)
        XCTAssertEqual(controller.leftPresentation, .hidden)

        // Opening left drawer over docked right panel, then tapping another item replaces target
        // and closes the left drawer.
        controller.toggleLeftSidebar()
        XCTAssertEqual(controller.leftPresentation, .drawer)
        controller.toggleRightDetail(routine)
        XCTAssertEqual(controller.rightDetailTarget, routine)
        XCTAssertTrue(controller.isRightPanelOpen)
        XCTAssertEqual(controller.leftPresentation, .hidden)

        // Tapping the already-open item toggles the right panel closed and clears the target.
        controller.toggleRightDetail(routine)
        XCTAssertNil(controller.rightDetailTarget)
        XCTAssertFalse(controller.isRightPanelOpen)
        XCTAssertEqual(controller.leftPresentation, .docked)

        // In portraitOverlay, scrim dismissal clears rightDetailTarget too.
        controller.update(usableWidth: 669)
        controller.openRightDetail(work)
        XCTAssertEqual(controller.rightPresentation, .drawer)
        XCTAssertEqual(controller.rightDetailTarget, work)
        controller.dismissDrawers()
        XCTAssertNil(controller.rightDetailTarget)
        XCTAssertFalse(controller.isRightPanelOpen)
    }
}
