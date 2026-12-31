import Observation
import SwiftUI
import XCTest
import os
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

    // MARK: - Reopen target memory, history mapping, and reveal bridge

    @MainActor
    func testReopenTargetRemembersPerBotAndNeverReturnsOverview() {
        let controller = TabletShellController(usableWidth: 1_194)

        // Fresh workspace falls back to Needs you when needs > 0, else Activity.
        XCTAssertEqual(
            controller.reopenTarget(for: "bot-atlas", needsCount: 2),
            .botPage(botId: "bot-atlas", page: .needsYou))
        XCTAssertEqual(
            controller.reopenTarget(for: "bot-atlas", needsCount: 0),
            .botPage(botId: "bot-atlas", page: .activity))

        // Opening a detail item stores it per workspace and survives closing.
        let work = RightDetailTarget.botPage(botId: "bot-atlas", page: .workItem("w-42"))
        controller.openRightDetail(work)
        controller.closeRightDetail()
        XCTAssertEqual(controller.reopenTarget(for: "bot-atlas", needsCount: 3), work)
        XCTAssertEqual(
            controller.reopenTarget(for: "bot-scout", needsCount: 1),
            .botPage(botId: "bot-scout", page: .needsYou))

        // Opening a second workspace's session keeps both workspaces independent.
        let session = RightDetailTarget.session(chatId: "chat-ws-1", botId: "bot-scout")
        controller.openRightDetail(session)
        controller.closeRightDetail()
        XCTAssertEqual(controller.reopenTarget(for: "bot-scout", needsCount: 0), session)
        XCTAssertEqual(controller.reopenTarget(for: "bot-atlas", needsCount: 0), work)

        // Overview is phone-only and must never overwrite or be returned by reopenTarget.
        controller.openRightDetail(.botPage(botId: "bot-atlas", page: .overview))
        XCTAssertEqual(controller.reopenTarget(for: "bot-atlas", needsCount: 0), work)
        XCTAssertEqual(
            TabletShellController.reopenTarget(
                for: "bot-new",
                lastTarget: .botPage(botId: "bot-new", page: .overview),
                needsCount: 0),
            .botPage(botId: "bot-new", page: .activity))
        XCTAssertEqual(
            TabletShellController.reopenTarget(
                for: "bot-new",
                lastTarget: .botPage(botId: "bot-new", page: .overview),
                needsCount: 4),
            .botPage(botId: "bot-new", page: .needsYou))

        // Mismatched botId on lastTarget falls back cleanly.
        XCTAssertEqual(
            TabletShellController.reopenTarget(
                for: "bot-other",
                lastTarget: work,
                needsCount: 0),
            .botPage(botId: "bot-other", page: .activity))
    }

    @MainActor
    func testRightDetailHistoryTargetAndRevealBridge() {
        let target = RightDetailTarget.history(botId: "bot-atlas")
        XCTAssertEqual(target.botId, "bot-atlas")
        XCTAssertEqual(target.id, "history:bot-atlas")

        // History target maps to the Lower Zone `.history` sidebar section.
        XCTAssertEqual(WorkspaceBoardCard.cardOf(target), .history)
        let drawn: Set<WorkspaceBoardCard> = [.needs, .topics, .routines, .projects, .connections, .history]
        XCTAssertEqual(
            WorkspaceBoardCard.focusedCard(wanted: WorkspaceBoardCard.cardOf(target), drawn: drawn), .history)

        // Reveal bridge issues monotonically increasing tokens so repeating the same hit still fires.
        let controller = TabletShellController(usableWidth: 883)
        XCTAssertNil(controller.pendingReveal)
        controller.revealTranscriptEntry("entry-1", in: "chat-bot-atlas")
        let first = controller.pendingReveal
        XCTAssertEqual(first?.chatId, "chat-bot-atlas")
        XCTAssertEqual(first?.entryId, "entry-1")
        XCTAssertEqual(first?.token, 1)

        controller.revealTranscriptEntry("entry-1", in: "chat-bot-atlas")
        XCTAssertEqual(controller.pendingReveal?.token, 2)
        XCTAssertNotEqual(controller.pendingReveal, first)
    }

    func testTabletChatOpenActionRoutesWorkspaceSessionsAndThreadsVsRegularSessions() {
        // Current workspace's own chat focuses the canvas rather than opening in right panel.
        XCTAssertEqual(
            TabletChatOpenAction.resolve(
                chatId: "chat-atlas",
                isWorkspaceChat: true,
                isReadOnlyThread: false,
                botId: "bot-atlas",
                workspaceSessionBotId: nil,
                activeBotId: "bot-atlas",
                activeBotChatId: "chat-atlas"),
            .focusCurrentWorkspaceChat)

        // Another workspace's chat switches the center canvas to that workspace.
        XCTAssertEqual(
            TabletChatOpenAction.resolve(
                chatId: "chat-scout",
                isWorkspaceChat: true,
                isReadOnlyThread: false,
                botId: "bot-scout",
                workspaceSessionBotId: nil,
                activeBotId: "bot-atlas"),
            .openWorkspaceInCanvas(botId: "bot-scout"))

        // Read-only hidden thread opens in RightDetailHost as `.thread`.
        XCTAssertEqual(
            TabletChatOpenAction.resolve(
                chatId: "thread-work-1",
                isWorkspaceChat: false,
                isReadOnlyThread: true,
                botId: "bot-atlas",
                workspaceSessionBotId: nil,
                activeBotId: "bot-atlas"),
            .openInRightPanel(.thread(chatId: "thread-work-1", botId: "bot-atlas")))

        // Workspace-started session opens in RightDetailHost as `.session`.
        XCTAssertEqual(
            TabletChatOpenAction.resolve(
                chatId: "chat-worker-1",
                isWorkspaceChat: false,
                isReadOnlyThread: false,
                botId: nil,
                workspaceSessionBotId: "bot-atlas",
                activeBotId: "bot-atlas"),
            .openInRightPanel(.session(chatId: "chat-worker-1", botId: "bot-atlas")))

        // Regular user session opens in the center canvas.
        XCTAssertEqual(
            TabletChatOpenAction.resolve(
                chatId: "chat-regular",
                isWorkspaceChat: false,
                isReadOnlyThread: false,
                botId: nil,
                workspaceSessionBotId: nil,
                activeBotId: "bot-atlas"),
            .openSessionInCanvas(chatId: "chat-regular"))
    }

    // MARK: - Duo iOS 27.1+ occlusion inset computation

    func testOcclusionInsetsZeroOnStandardPhoneAndPad() {
        // No occlusions -> zero.
        XCTAssertEqual(
            OcclusionInsets.compute(
                bounds: CGRect(x: 0, y: 0, width: 1_194, height: 834),
                safeAreaInsets: EdgeInsets(top: 24, leading: 0, bottom: 20, trailing: 0),
                occlusions: []),
            .zero)

        // Standard iPhone Dynamic Island fully covered by top safe area -> zero.
        XCTAssertEqual(
            OcclusionInsets.compute(
                bounds: CGRect(x: 0, y: 0, width: 393, height: 852),
                safeAreaInsets: EdgeInsets(top: 59, leading: 0, bottom: 34, trailing: 0),
                occlusions: [CGRect(x: 133, y: 11, width: 126, height: 37)]),
            .zero)

        // Standard iPhone landscape Dynamic Island fully covered by leading safe area -> zero.
        XCTAssertEqual(
            OcclusionInsets.compute(
                bounds: CGRect(x: 0, y: 0, width: 852, height: 393),
                safeAreaInsets: EdgeInsets(top: 0, leading: 59, bottom: 21, trailing: 59),
                occlusions: [CGRect(x: 11, y: 133, width: 37, height: 126)]),
            .zero)
    }

    func testOcclusionInsetsComputesExactDeltaWhenOcclusionIntrudesPastSafeArea() {
        // Duo right Vertical Bar intruding 50pt when trailing safeAreaInset is 0.
        let fullTrailing = OcclusionInsets.compute(
            bounds: CGRect(x: 0, y: 0, width: 933, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 0, bottom: 20, trailing: 0),
            occlusions: [CGRect(x: 883, y: 80, width: 50, height: 509)])
        XCTAssertEqual(fullTrailing, OcclusionInsets(top: 0, leading: 0, bottom: 0, trailing: 50))

        // Partial safe area coverage (20pt already covered) -> only 30pt extra needed.
        let partialTrailing = OcclusionInsets.compute(
            bounds: CGRect(x: 0, y: 0, width: 933, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 0, bottom: 20, trailing: 20),
            occlusions: [CGRect(x: 883, y: 80, width: 50, height: 509)])
        XCTAssertEqual(partialTrailing, OcclusionInsets(top: 0, leading: 0, bottom: 0, trailing: 30))

        // Fully covered by trailing safe area -> zero extra inset.
        let coveredTrailing = OcclusionInsets.compute(
            bounds: CGRect(x: 0, y: 0, width: 933, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 0, bottom: 20, trailing: 50),
            occlusions: [CGRect(x: 883, y: 80, width: 50, height: 509)])
        XCTAssertEqual(coveredTrailing, .zero)

        // Top camera cutout protruding 12pt past top safe area + trailing rail intruding 44pt.
        let combined = OcclusionInsets.compute(
            bounds: CGRect(x: 0, y: 0, width: 883, height: 669),
            safeAreaInsets: EdgeInsets(top: 20, leading: 0, bottom: 20, trailing: 0),
            occlusions: [
                CGRect(x: 420, y: 8, width: 24, height: 24),
                CGRect(x: 839, y: 120, width: 44, height: 420),
            ])
        XCTAssertEqual(combined, OcclusionInsets(top: 12, leading: 0, bottom: 0, trailing: 44))

        // Leading occlusion (rotated landscape) & empty/out-of-bounds rects ignored.
        let leading = OcclusionInsets.compute(
            bounds: CGRect(x: 0, y: 0, width: 883, height: 669),
            safeAreaInsets: EdgeInsets(),
            occlusions: [
                .zero,
                .null,
                CGRect(x: 950, y: 0, width: 40, height: 400),
                CGRect(x: 0, y: 100, width: 36, height: 400),
            ])
        XCTAssertEqual(leading, OcclusionInsets(top: 0, leading: 36, bottom: 0, trailing: 0))
    }

    func testDuoVerticalRailMetricsInactiveOnIPadAndActiveOnDuo() {
        let ipad = DuoVerticalRailMetrics.resolve(
            edge: .unspecified,
            fullBounds: CGRect(x: 0, y: 0, width: 1_194, height: 834),
            safeAreaInsets: EdgeInsets(top: 24, leading: 0, bottom: 20, trailing: 0),
            occlusions: [])
        XCTAssertFalse(ipad.isActive)
        XCTAssertEqual(ipad, .none)

        // Duo unfolded landscape with active status cluster occlusion centered 48pt from trailing edge.
        let duoWithStatus = DuoVerticalRailMetrics.resolve(
            edge: .trailing,
            fullBounds: CGRect(x: 0, y: 0, width: 951, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 0, bottom: 20, trailing: 84),
            occlusions: [CGRect(x: 883, y: 34, width: 40, height: 70)])
        XCTAssertTrue(duoWithStatus.isActive)
        XCTAssertEqual(duoWithStatus.edge, .trailing)
        XCTAssertEqual(duoWithStatus.laneWidth, 84)
        XCTAssertEqual(duoWithStatus.centerFromEdge, 48, accuracy: 0.5)
        XCTAssertEqual(duoWithStatus.contentTopY, 122, accuracy: 0.5)

        // Fallback without occlusions still aligns cleanly inside the trailing lane.
        let duoFallback = DuoVerticalRailMetrics.resolve(
            edge: .trailing,
            fullBounds: CGRect(x: 0, y: 0, width: 951, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 0, bottom: 20, trailing: 84),
            occlusions: [])
        XCTAssertTrue(duoFallback.isActive)
        XCTAssertGreaterThanOrEqual(duoFallback.centerFromEdge, 44)
        XCTAssertGreaterThanOrEqual(duoFallback.contentTopY, 122)

        // Leading vertical bar (RTL / inverted orientation) mirrors cleanly.
        let duoLeading = DuoVerticalRailMetrics.resolve(
            edge: .leading,
            fullBounds: CGRect(x: 0, y: 0, width: 951, height: 669),
            safeAreaInsets: EdgeInsets(top: 0, leading: 84, bottom: 20, trailing: 0),
            occlusions: [CGRect(x: 28, y: 34, width: 40, height: 76)])
        XCTAssertTrue(duoLeading.isActive)
        XCTAssertEqual(duoLeading.edge, .leading)
        XCTAssertEqual(duoLeading.centerFromEdge, 48, accuracy: 0.5)
        XCTAssertEqual(duoLeading.contentTopY, 128, accuracy: 0.5)
    }

    func testRightPanelGlassGeometryHarmonizesWithDuoVerticalRailAndIPadBezel() {
        // iPhone Duo unfolded landscape (.twoColumn + vertical rail):
        // 380pt width aligns past the 475.5pt hinge crease, 24pt corner radius
        // matches the 48pt vertical rail pill curvature, 4pt trailing inset leaves
        // a 16pt breathing channel before the rail pill.
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelWidth(for: .twoColumn, hasVerticalRail: true), 380)
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelCornerRadius(concentric: 36, hasVerticalRail: true), 24)
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelTrailingInset(hasVerticalRail: true), 4)

        // iPad (.twoColumn & .threeColumn without vertical rail):
        // keeps standard panel widths, bezel-concentric corners, and 10pt outer inset.
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelWidth(for: .twoColumn, hasVerticalRail: false), 368)
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelWidth(for: .threeColumn, hasVerticalRail: false), 368)
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelCornerRadius(concentric: 26, hasVerticalRail: false), 26)
        XCTAssertNil(TabletGlassPanelStyle.rightPanelCornerRadius(concentric: nil, hasVerticalRail: false))
        XCTAssertEqual(TabletGlassPanelStyle.rightPanelTrailingInset(hasVerticalRail: false), 10)
    }

    @MainActor
    func testCanvasScrollAmbientModelFiltersJitterAndNonFiniteOffsets() {
        let model = CanvasScrollAmbientModel()
        XCTAssertEqual(model.scrollY, 0)

        // Sub-0.5pt jitter is ignored.
        model.update(scrollY: 0.3)
        XCTAssertEqual(model.scrollY, 0)

        // Real scroll updates land immediately (including negative rubber-band).
        model.update(scrollY: 180)
        XCTAssertEqual(model.scrollY, 180)
        model.update(scrollY: -42)
        XCTAssertEqual(model.scrollY, -42)

        // Non-finite inputs are ignored.
        model.update(scrollY: .nan)
        model.update(scrollY: .infinity)
        XCTAssertEqual(model.scrollY, -42)

        model.reset()
        XCTAssertEqual(model.scrollY, 0)
    }

    func testSidebarAmbientParallaxMovesMonotonicallyWithScrollAndWrapsSeamlessly() {
        let tile = SidebarAmbientParallax.tileHeight(for: 669)
        XCTAssertEqual(tile, SidebarAmbientParallax.minimumTileHeight)
        XCTAssertEqual(SidebarAmbientParallax.tileHeight(for: 1_376), 1_376)

        // Resting and Reduce Motion stay pinned at 0.
        XCTAssertEqual(SidebarAmbientParallax.wrappedOffset(scrollY: 0, tileHeight: tile, reduceMotion: false), 0)
        XCTAssertEqual(SidebarAmbientParallax.wrappedOffset(scrollY: 420, tileHeight: tile, reduceMotion: true), 0)
        XCTAssertEqual(SidebarAmbientParallax.wrappedOffset(scrollY: .nan, tileHeight: tile, reduceMotion: false), 0)

        // Stepping scrollY upward (finger dragging up, content moving up) ALWAYS
        // moves the unwrapped visual position strictly upward (delta < 0),
        // even across multiple tile-wrap boundaries.
        let step: CGFloat = 100
        let expectedDelta = -step * SidebarAmbientParallax.factor
        var previous = SidebarAmbientParallax.wrappedOffset(scrollY: -300, tileHeight: tile, reduceMotion: false)
        for sample in stride(from: CGFloat(-200), through: 5_000, by: step) {
            let current = SidebarAmbientParallax.wrappedOffset(scrollY: sample, tileHeight: tile, reduceMotion: false)
            XCTAssertGreaterThanOrEqual(current, -tile)
            XCTAssertLessThanOrEqual(current, 0)
            var delta = current - previous
            if delta > tile / 2 { delta -= tile }
            if delta < -tile / 2 { delta += tile }
            XCTAssertEqual(delta, expectedDelta, accuracy: 0.001, "Direction reversed at scrollY=\(sample)")
            previous = current
        }

        // Stepping scrollY downward (finger dragging down, content moving down)
        // ALWAYS moves the visual position strictly downward (delta > 0).
        previous = SidebarAmbientParallax.wrappedOffset(scrollY: 1_200, tileHeight: tile, reduceMotion: false)
        for sample in stride(from: CGFloat(1_100), through: -400, by: -step) {
            let current = SidebarAmbientParallax.wrappedOffset(scrollY: sample, tileHeight: tile, reduceMotion: false)
            XCTAssertGreaterThanOrEqual(current, -tile)
            XCTAssertLessThanOrEqual(current, 0)
            var delta = current - previous
            if delta > tile / 2 { delta -= tile }
            if delta < -tile / 2 { delta += tile }
            XCTAssertEqual(delta, -expectedDelta, accuracy: 0.001, "Direction reversed at scrollY=\(sample)")
            previous = current
        }
    }

    func testBotStyleHueLookupMatchesPalette() {
        XCTAssertEqual(BotStyle.hue("indigo"), 277)
        XCTAssertEqual(BotStyle.hue("teal"), 185)
        XCTAssertNil(BotStyle.hue(nil))
        XCTAssertNil(BotStyle.hue("unknown"))
    }

    // MARK: - Non-reflowing shell geometry, bitmap backdrop cache, and granular observation

    func testTabletShellLayoutMetricsResolveExactRestingGeometryForDuoAndIPad() {
        // Duo unfolded landscape (867x669, .twoColumn, vertical rail active):
        var duo = AdaptiveShellState(usableWidth: 867)
        let duoResting = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 867, height: 669),
            layout: duo,
            hasRightPanelContent: false,
            hasVerticalRail: true)
        XCTAssertEqual(duoResting.canvasWidth, 567)
        XCTAssertEqual(duoResting.canvasOffsetX, 300)
        XCTAssertEqual(duoResting.leftOffsetX, 10)
        XCTAssertTrue(duoResting.isLeftDocked)
        XCTAssertTrue(duoResting.isLeftVisible)
        XCTAssertFalse(duoResting.isRightDocked)
        XCTAssertFalse(duoResting.isRightVisible)
        XCTAssertGreaterThanOrEqual(duoResting.rightOffsetX, duoResting.rightWidth + duoResting.rightTrailingInset + 40)
        XCTAssertEqual(duoResting.railClearance(hasVerticalRail: true), 1)
        XCTAssertEqual(duoResting.railClearance(hasVerticalRail: false), 0)
        XCTAssertFalse(duoResting.showsScrim)

        // Opening right panel auto-tucks left sidebar and aligns right edge to Duo hinge.
        duo.setRightPanelOpen(true)
        let duoRightOpen = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 867, height: 669),
            layout: duo,
            hasRightPanelContent: true,
            hasVerticalRail: true)
        XCTAssertEqual(duoRightOpen.canvasWidth, 477)
        XCTAssertEqual(duoRightOpen.canvasOffsetX, 0)
        XCTAssertEqual(duoRightOpen.rightWidth, 380)
        XCTAssertEqual(duoRightOpen.rightTrailingInset, 4)
        XCTAssertEqual(duoRightOpen.rightOffsetX, 0)
        XCTAssertFalse(duoRightOpen.isLeftVisible)
        XCTAssertLessThan(duoRightOpen.leftOffsetX, -300)
        XCTAssertTrue(duoRightOpen.isRightDocked)
        XCTAssertTrue(duoRightOpen.isRightVisible)
        XCTAssertEqual(duoRightOpen.railClearance(hasVerticalRail: true), 0)
        XCTAssertFalse(duoRightOpen.showsScrim)

        // Opening left drawer over docked right panel does not shift or resize canvas.
        duo.toggleLeftSidebar()
        let duoLeftDrawer = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 867, height: 669),
            layout: duo,
            hasRightPanelContent: true,
            hasVerticalRail: true)
        XCTAssertEqual(duoLeftDrawer.canvasWidth, 477)
        XCTAssertEqual(duoLeftDrawer.canvasOffsetX, 0)
        XCTAssertEqual(duoLeftDrawer.leftOffsetX, 10)
        XCTAssertTrue(duoLeftDrawer.isLeftDrawer)
        XCTAssertTrue(duoLeftDrawer.showsScrim)

        // iPad 13" landscape (.threeColumn, no vertical rail):
        var ipad = AdaptiveShellState(usableWidth: 1_376)
        let ipadResting = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 1_376, height: 1_032),
            layout: ipad,
            hasRightPanelContent: false,
            hasVerticalRail: false)
        XCTAssertEqual(ipadResting.canvasWidth, 1_076)
        XCTAssertEqual(ipadResting.canvasOffsetX, 300)
        XCTAssertEqual(ipadResting.canvasCenterShift, 150)

        ipad.setRightPanelOpen(true)
        let ipadThreeCol = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 1_376, height: 1_032),
            layout: ipad,
            hasRightPanelContent: true,
            hasVerticalRail: false)
        XCTAssertEqual(ipadThreeCol.canvasWidth, 694)
        XCTAssertEqual(ipadThreeCol.canvasOffsetX, 300)
        XCTAssertEqual(ipadThreeCol.canvasCenterShift, -41)
        XCTAssertEqual(ipadThreeCol.rightWidth, 368)
        XCTAssertEqual(ipadThreeCol.rightTrailingInset, 10)

        // Duo unfolded portrait (.portraitOverlay): drawers never resize or offset canvas.
        var portrait = AdaptiveShellState(usableWidth: 669)
        portrait.toggleLeftSidebar()
        let portraitLeft = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: false,
            hasVerticalRail: true)
        XCTAssertEqual(portraitLeft.canvasWidth, 669)
        XCTAssertEqual(portraitLeft.canvasOffsetX, 0)
        XCTAssertTrue(portraitLeft.isLeftDrawer)
        XCTAssertTrue(portraitLeft.showsScrim)

        // Leading occlusion (e.g. rotated Duo rail) pushes the hidden left sidebar fully offscreen.
        portrait.closeLeftDrawer()
        let portraitLeadingRail = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: false,
            hasVerticalRail: true,
            leadingOcclusion: 60)
        XCTAssertLessThan(portraitLeadingRail.leftOffsetX, -(portraitLeadingRail.leftWidth + 60))
    }

    @MainActor
    func testSidebarAmbientTileCacheReusesBitmapAcrossScrollAndSameBucket() {
        let cache = SidebarAmbientTileCache.shared
        let first = cache.tile(workspaceHue: 277, isDark: false, width: 286, height: 720)
        let rendersAfterFirst = cache.renders
        XCTAssertGreaterThan(first.size.width, 0)
        XCTAssertGreaterThan(first.size.height, 0)
        XCTAssertEqual(first.scale, 1.0)

        // Repeated call in the same bucket hits cache with zero extra renders.
        let second = cache.tile(workspaceHue: 277, isDark: false, width: 286, height: 720)
        XCTAssertEqual(cache.renders, rendersAfterFirst)
        XCTAssertTrue(first === second)

        // Switching theme renders a distinct tile.
        let dark = cache.tile(workspaceHue: 277, isDark: true, width: 286, height: 720)
        XCTAssertEqual(cache.renders, rendersAfterFirst + 1)
        XCTAssertFalse(first === dark)
    }

    @MainActor
    func testControllerGranularObservationIsolatesUnrelatedPanelToggles() {
        let controller = TabletShellController(usableWidth: 1_376)
        let rightInvalidated = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = controller.isRightPanelOpen
            _ = controller.rightDetailTarget
        } onChange: {
            rightInvalidated.withLock { $0 = true }
        }

        // Collapsing and restoring the left sidebar in three-column mode must
        // NOT invalidate observers that only read right-panel properties.
        controller.toggleLeftSidebar()
        XCTAssertFalse(rightInvalidated.withLock { $0 })
        controller.toggleLeftSidebar()
        XCTAssertFalse(rightInvalidated.withLock { $0 })

        // Opening the right panel DOES invalidate right-panel observers.
        controller.openRightDetail(.botPage(botId: "bot-atlas", page: .activity))
        XCTAssertTrue(rightInvalidated.withLock { $0 })
    }

    func testPortraitOverlayDrawersKeepRailClearanceConstantAndSlideRightPanelOffscreen() {
        var portrait = AdaptiveShellState(usableWidth: 669)
        let resting = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: false,
            hasVerticalRail: true)
        XCTAssertEqual(resting.canvasWidth, 669)
        XCTAssertEqual(resting.railClearance(hasVerticalRail: true), 1)
        XCTAssertFalse(resting.isRightDocked)
        XCTAssertGreaterThan(resting.rightOffsetX, resting.rightWidth)

        // Opening the right drawer in .portraitOverlay must NOT dock or change
        // railClearance (avoiding a needless 1pt canvas width reflow).
        portrait.setRightPanelOpen(true)
        let rightDrawer = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: true,
            hasVerticalRail: true)
        XCTAssertEqual(rightDrawer.canvasWidth, 669)
        XCTAssertEqual(rightDrawer.railClearance(hasVerticalRail: true), 1)
        XCTAssertFalse(rightDrawer.isRightDocked)
        XCTAssertTrue(rightDrawer.isRightDrawer)
        XCTAssertTrue(rightDrawer.isRightVisible)
        XCTAssertEqual(rightDrawer.rightOffsetX, 0)
    }

    func testPanelSettleDelayOutlastsSpringDecelerationTail() {
        XCTAssertGreaterThanOrEqual(TabletGlassPanelStyle.panelSettleDelay, .milliseconds(550))
        XCTAssertGreaterThanOrEqual(TabletGlassPanelStyle.dockedWidenDelay, .milliseconds(280))
        XCTAssertGreaterThanOrEqual(TabletGlassPanelStyle.dockedNarrowDelay, .milliseconds(280))
        XCTAssertLessThan(TabletGlassPanelStyle.dockedWidenDelay, TabletGlassPanelStyle.panelSettleDelay)
        XCTAssertLessThan(TabletGlassPanelStyle.dockedNarrowDelay, TabletGlassPanelStyle.panelSettleDelay)
    }

    @MainActor
    func testDockedCanvasWidthHoldDefersWideningAndNarrowingAndCancelsOnReversalResizeOrReduceMotion() async {
        let hold = DockedCanvasWidthHold()

        // Cold mount (`animateLayout: false`): snaps directly and commits baseline.
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: false,
                reduceMotion: false),
            .init(width: 534, centerShift: 150, animateOffset: true, isWideningSlide: false, holdDirection: nil))
        hold.commit(
            targetWidth: 534,
            targetMinX: 300,
            containerWidth: 834,
            animateLayout: false,
            reduceMotion: false)
        XCTAssertFalse(hold.hasActiveHold)

        // Frame 0 of docked left close (`534 -> 834` at fixed `834`) must hold `534`
        // BEFORE `.onChange` calls `commit(...)`.
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 834,
                targetMinX: 0,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 534, centerShift: 0, animateOffset: true, isWideningSlide: true, holdDirection: .widening))

        // Commit starts the deferred widen timer; wait on `releaseGeneration`
        // directly (no test sleep) until the timer releases the hold in one pass.
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            withObservationTracking {
                _ = hold.releaseGeneration
            } onChange: {
                Task { @MainActor in
                    continuation.resume()
                }
            }
            hold.commit(
                targetWidth: 834,
                targetMinX: 0,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false,
                widenDelay: .milliseconds(1))
            XCTAssertTrue(hold.hasActiveHold)
            XCTAssertEqual(hold.activeDirection, .widening)
            XCTAssertEqual(
                hold.resolve(
                    targetWidth: 834,
                    targetMinX: 0,
                    containerWidth: 834,
                    animateLayout: true,
                    reduceMotion: false),
                .init(width: 534, centerShift: 0, animateOffset: true, isWideningSlide: true, holdDirection: .widening))
        }
        XCTAssertFalse(hold.hasActiveHold)
        XCTAssertEqual(hold.releaseGeneration, 1)
        // Release pass suppresses offset animation so width & centerShift snap atomically.
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 834,
                targetMinX: 0,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 834, centerShift: 0, animateOffset: false, isWideningSlide: false, holdDirection: nil))

        // Narrowing (opening docked left `834 -> 534`) ALSO holds `834` symmetrically
        // on frame 0 (anchored inside `[0, 834]`) and releases after `narrowDelay`.
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 834, centerShift: 0, animateOffset: true, isWideningSlide: false, holdDirection: .narrowing))

        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            withObservationTracking {
                _ = hold.releaseGeneration
            } onChange: {
                Task { @MainActor in
                    continuation.resume()
                }
            }
            hold.commit(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false,
                narrowDelay: .milliseconds(1))
            XCTAssertTrue(hold.hasActiveHold)
            XCTAssertEqual(hold.activeDirection, .narrowing)
        }
        XCTAssertFalse(hold.hasActiveHold)
        XCTAssertEqual(hold.releaseGeneration, 2)
        // Release snaps width `834 -> 534` and centerShift `0 -> +150` atomically (animateOffset: false).
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 534, centerShift: 150, animateOffset: false, isWideningSlide: false, holdDirection: nil))

        // Mid-slide reversal of a widening hold (`534 -> 834 -> 534`) cancels immediately.
        hold.commit(
            targetWidth: 834,
            targetMinX: 0,
            containerWidth: 834,
            animateLayout: true,
            reduceMotion: false,
            widenDelay: .seconds(5))
        XCTAssertEqual(hold.activeDirection, .widening)
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 534, centerShift: 150, animateOffset: true, isWideningSlide: false, holdDirection: nil))
        hold.commit(
            targetWidth: 534,
            targetMinX: 300,
            containerWidth: 834,
            animateLayout: true,
            reduceMotion: false)
        XCTAssertFalse(hold.hasActiveHold)

        // Mid-slide reversal of a narrowing hold (`534 -> 452 -> 534`) cancels immediately
        // and selects the closing curve (`isWideningSlide: true`) with zero extra reflow.
        hold.commit(
            targetWidth: 452,
            targetMinX: 0,
            containerWidth: 834,
            animateLayout: true,
            reduceMotion: false,
            narrowDelay: .seconds(5))
        XCTAssertEqual(hold.activeDirection, .narrowing)
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 534, centerShift: 150, animateOffset: true, isWideningSlide: true, holdDirection: nil))
        hold.commit(
            targetWidth: 534,
            targetMinX: 300,
            containerWidth: 834,
            animateLayout: true,
            reduceMotion: false)
        XCTAssertFalse(hold.hasActiveHold)

        // Container resize (rotation / multitasking split) snaps immediately.
        hold.commit(
            targetWidth: 452,
            targetMinX: 0,
            containerWidth: 834,
            animateLayout: true,
            reduceMotion: false,
            narrowDelay: .seconds(5))
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 1_194,
                targetMinX: 0,
                containerWidth: 1_194,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 1_194, centerShift: 0, animateOffset: true, isWideningSlide: false, holdDirection: nil))
        hold.commit(
            targetWidth: 1_194,
            targetMinX: 0,
            containerWidth: 1_194,
            animateLayout: true,
            reduceMotion: false)
        XCTAssertFalse(hold.hasActiveHold)

        // Reduce Motion never defers narrowing or widening.
        hold.commit(
            targetWidth: 694,
            targetMinX: 300,
            containerWidth: 1_376,
            animateLayout: false,
            reduceMotion: false)
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 1_076,
                targetMinX: 300,
                containerWidth: 1_376,
                animateLayout: true,
                reduceMotion: true),
            .init(width: 1_076, centerShift: 150, animateOffset: true, isWideningSlide: false, holdDirection: nil))

        // Closing a second docked panel in `.threeColumn` while the first widen hold
        // is active keeps the narrower `694` width until both closes finish.
        hold.commit(
            targetWidth: 994,
            targetMinX: 0,
            containerWidth: 1_376,
            animateLayout: true,
            reduceMotion: false,
            widenDelay: .seconds(5))
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 1_376,
                targetMinX: 0,
                containerWidth: 1_376,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 694, centerShift: 0, animateOffset: true, isWideningSlide: true, holdDirection: .widening))
        hold.commit(
            targetWidth: 1_376,
            targetMinX: 0,
            containerWidth: 1_376,
            animateLayout: true,
            reduceMotion: false,
            widenDelay: .seconds(5))
        XCTAssertEqual(
            hold.resolve(
                targetWidth: 1_376,
                targetMinX: 0,
                containerWidth: 1_376,
                animateLayout: true,
                reduceMotion: false),
            .init(width: 694, centerShift: 0, animateOffset: true, isWideningSlide: true, holdDirection: .widening))
        hold.cancel()
    }

    @MainActor
    func testDockedCanvasNarrowingGeometryPreservesDuoSafeAreaAndZeroJumpAcrossAllTiers() async {
        func frameSpan(resolution: DockedCanvasWidthHold.Resolution, containerWidth: CGFloat) -> (
            minX: CGFloat, maxX: CGFloat
        ) {
            let center = containerWidth / 2 + resolution.centerShift
            return (center - resolution.width / 2, center + resolution.width / 2)
        }

        // 1. iPhone Duo `.twoColumn` (`867x669`, `hasVerticalRail: true`):
        //    left docked (`566pt`, `[300, 866]`) -> open right (`477pt`, `[0, 477]`).
        do {
            let hold = DockedCanvasWidthHold()
            var duo = AdaptiveShellState(usableWidth: 867)
            let before = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 867, height: 669),
                layout: duo,
                hasRightPanelContent: false,
                hasVerticalRail: true)
            let beforeW = before.canvasWidth - before.railClearance(hasVerticalRail: true)
            XCTAssertEqual(beforeW, 566)
            hold.commit(
                targetWidth: beforeW,
                targetMinX: before.canvasOffsetX,
                containerWidth: before.containerWidth,
                animateLayout: false,
                reduceMotion: false)

            duo.setRightPanelOpen(true)
            let after = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 867, height: 669),
                layout: duo,
                hasRightPanelContent: true,
                hasVerticalRail: true)
            let afterW = after.canvasWidth - after.railClearance(hasVerticalRail: true)
            XCTAssertEqual(afterW, 477)

            let held = hold.resolve(
                targetWidth: afterW,
                targetMinX: after.canvasOffsetX,
                containerWidth: after.containerWidth,
                hasVerticalRail: true,
                animateLayout: true,
                reduceMotion: false)
            let span = frameSpan(resolution: held, containerWidth: 867)
            XCTAssertEqual(held.holdDirection, .narrowing)
            XCTAssertEqual(held.width, 566)
            XCTAssertTrue(held.animateOffset)
            XCTAssertEqual(span.minX, 0, accuracy: 0.01)
            XCTAssertEqual(span.maxX, 566, accuracy: 0.01)
            // Strictly inside Duo's `containerWidth - 1` (84pt Vertical Bar safe area invariant).
            XCTAssertLessThan(span.maxX, 867)

            // Release snaps `566 -> 477` with `animateOffset: false` and preserves `minX == 0`.
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                withObservationTracking {
                    _ = hold.releaseGeneration
                } onChange: {
                    Task { @MainActor in continuation.resume() }
                }
                hold.commit(
                    targetWidth: afterW,
                    targetMinX: after.canvasOffsetX,
                    containerWidth: after.containerWidth,
                    animateLayout: true,
                    reduceMotion: false,
                    narrowDelay: .milliseconds(1))
            }
            let released = hold.resolve(
                targetWidth: afterW,
                targetMinX: after.canvasOffsetX,
                containerWidth: after.containerWidth,
                hasVerticalRail: true,
                animateLayout: true,
                reduceMotion: false)
            let releasedSpan = frameSpan(resolution: released, containerWidth: 867)
            XCTAssertEqual(released.width, 477)
            XCTAssertFalse(released.animateOffset)
            XCTAssertEqual(releasedSpan.minX, 0, accuracy: 0.01)
            XCTAssertEqual(releasedSpan.maxX, 477, accuracy: 0.01)
        }

        // 2. iPhone Duo `.twoColumn` collapsed (`866pt`, `[0, 866]`) -> open right (`477pt`)
        //    and collapsed (`866pt`) -> open left (`566pt`): BOTH stay strictly `< 867` (`maxX == 866`).
        for openRight in [true, false] {
            let hold = DockedCanvasWidthHold()
            var duo = AdaptiveShellState(usableWidth: 867, isLeftSidebarCollapsed: true)
            let before = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 867, height: 669),
                layout: duo,
                hasRightPanelContent: false,
                hasVerticalRail: true)
            let beforeW = before.canvasWidth - before.railClearance(hasVerticalRail: true)
            XCTAssertEqual(beforeW, 866)
            hold.commit(
                targetWidth: beforeW,
                targetMinX: before.canvasOffsetX,
                containerWidth: before.containerWidth,
                animateLayout: false,
                reduceMotion: false)

            if openRight {
                duo.setRightPanelOpen(true)
            } else {
                duo.openLeftSidebar()
            }
            let after = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 867, height: 669),
                layout: duo,
                hasRightPanelContent: openRight,
                hasVerticalRail: true)
            let afterW = after.canvasWidth - after.railClearance(hasVerticalRail: true)
            let held = hold.resolve(
                targetWidth: afterW,
                targetMinX: after.canvasOffsetX,
                containerWidth: after.containerWidth,
                hasVerticalRail: true,
                animateLayout: true,
                reduceMotion: false)
            let span = frameSpan(resolution: held, containerWidth: 867)
            XCTAssertEqual(held.holdDirection, .narrowing)
            XCTAssertEqual(held.width, 866)
            XCTAssertEqual(span.minX, 0, accuracy: 0.01)
            XCTAssertEqual(span.maxX, 866, accuracy: 0.01)
            XCTAssertLessThan(span.maxX, 867)
        }

        // 3. iPad 11" portrait `.twoColumn` (`834x1194`, left docked `534 -> 452`).
        do {
            let hold = DockedCanvasWidthHold()
            hold.commit(
                targetWidth: 534,
                targetMinX: 300,
                containerWidth: 834,
                animateLayout: false,
                reduceMotion: false)
            let held = hold.resolve(
                targetWidth: 452,
                targetMinX: 0,
                containerWidth: 834,
                hasVerticalRail: false,
                animateLayout: true,
                reduceMotion: false)
            let span = frameSpan(resolution: held, containerWidth: 834)
            XCTAssertEqual(held.holdDirection, .narrowing)
            XCTAssertEqual(held.width, 534)
            XCTAssertEqual(span.minX, 0, accuracy: 0.01)
            XCTAssertEqual(span.maxX, 534, accuracy: 0.01)
        }

        // 4. iPad 11" landscape `.threeColumn` (`1194x834`):
        //    left docked (`894`, `[300, 1194]`) -> left+right (`512`, `[300, 812]`): stays anchored at `[300, 1194]`.
        //    right docked (`812`, `[0, 812]`) -> left+right (`512`, `[300, 812]`): stays anchored at `[0, 812]`.
        do {
            let hold = DockedCanvasWidthHold()
            hold.commit(
                targetWidth: 894,
                targetMinX: 300,
                containerWidth: 1_194,
                animateLayout: false,
                reduceMotion: false)
            let heldFromLeft = hold.resolve(
                targetWidth: 512,
                targetMinX: 300,
                containerWidth: 1_194,
                animateLayout: true,
                reduceMotion: false)
            let spanFromLeft = frameSpan(resolution: heldFromLeft, containerWidth: 1_194)
            XCTAssertEqual(heldFromLeft.holdDirection, .narrowing)
            XCTAssertEqual(heldFromLeft.width, 894)
            XCTAssertEqual(spanFromLeft.minX, 300, accuracy: 0.01)
            XCTAssertEqual(spanFromLeft.maxX, 1_194, accuracy: 0.01)

            let holdFromRight = DockedCanvasWidthHold()
            holdFromRight.commit(
                targetWidth: 812,
                targetMinX: 0,
                containerWidth: 1_194,
                animateLayout: false,
                reduceMotion: false)
            let heldFromRight = holdFromRight.resolve(
                targetWidth: 512,
                targetMinX: 300,
                containerWidth: 1_194,
                animateLayout: true,
                reduceMotion: false)
            let spanFromRight = frameSpan(resolution: heldFromRight, containerWidth: 1_194)
            XCTAssertEqual(heldFromRight.holdDirection, .narrowing)
            XCTAssertEqual(heldFromRight.width, 812)
            XCTAssertEqual(spanFromRight.minX, 0, accuracy: 0.01)
            XCTAssertEqual(spanFromRight.maxX, 812, accuracy: 0.01)

            // Chained double-narrowing in `.threeColumn` (`1194 -> 894 -> 512`) keeps `1194`.
            let chained = DockedCanvasWidthHold()
            chained.commit(
                targetWidth: 1_194,
                targetMinX: 0,
                containerWidth: 1_194,
                animateLayout: false,
                reduceMotion: false)
            chained.commit(
                targetWidth: 894,
                targetMinX: 300,
                containerWidth: 1_194,
                animateLayout: true,
                reduceMotion: false,
                narrowDelay: .seconds(5))
            let secondNarrow = chained.resolve(
                targetWidth: 512,
                targetMinX: 300,
                containerWidth: 1_194,
                animateLayout: true,
                reduceMotion: false)
            XCTAssertEqual(secondNarrow.holdDirection, .narrowing)
            XCTAssertEqual(secondNarrow.width, 1_194)
            chained.cancel()
        }

        // 5. `.portraitOverlay` (`669x951`, `hasVerticalRail: true`): opening drawer keeps
        //    `canvasWidth - railClearance == 668` unchanged -> no hold.
        do {
            let hold = DockedCanvasWidthHold()
            var portrait = AdaptiveShellState(usableWidth: 669)
            let before = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 669, height: 951),
                layout: portrait,
                hasRightPanelContent: false,
                hasVerticalRail: true)
            let beforeW = before.canvasWidth - before.railClearance(hasVerticalRail: true)
            hold.commit(
                targetWidth: beforeW,
                targetMinX: before.canvasOffsetX,
                containerWidth: before.containerWidth,
                animateLayout: false,
                reduceMotion: false)

            portrait.setRightPanelOpen(true)
            let after = TabletShellLayoutMetrics.resolve(
                containerSize: CGSize(width: 669, height: 951),
                layout: portrait,
                hasRightPanelContent: true,
                hasVerticalRail: true)
            let afterW = after.canvasWidth - after.railClearance(hasVerticalRail: true)
            let resolved = hold.resolve(
                targetWidth: afterW,
                targetMinX: after.canvasOffsetX,
                containerWidth: after.containerWidth,
                hasVerticalRail: true,
                animateLayout: true,
                reduceMotion: false)
            XCTAssertNil(resolved.holdDirection)
            XCTAssertEqual(resolved.width, 668)
            XCTAssertFalse(hold.hasActiveHold)
        }
    }

    @MainActor
    func testRightPanelInteractivityGateNotifiesOnlyObservedLeafOnChanges() {
        let gate = RightPanelInteractivityGate(isInteractive: false)
        let notified = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = gate.isInteractive
        } onChange: {
            notified.withLock { $0 = true }
        }

        XCTAssertFalse(gate.isInteractive)
        gate.isInteractive = true
        XCTAssertTrue(notified.withLock { $0 })
        XCTAssertTrue(gate.isInteractive)
    }

    func testTabletShellSlideDirectionsMatchOpenCloseAndTwoColumnSwaps() {
        // Portrait drawer open vs close.
        var portrait = AdaptiveShellState(usableWidth: 669)
        portrait.toggleLeftSidebar()
        let portraitOpenMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: false,
            hasVerticalRail: true)
        let portraitOpenDir = TabletShellSlideDirections.resolve(
            metrics: portraitOpenMetrics, isCanvasWidening: false, leftWasDrawer: false)
        XCTAssertEqual(portraitOpenDir.left, .opening)
        XCTAssertEqual(portraitOpenDir.scrim, .opening)

        portrait.closeLeftDrawer()
        let portraitCloseMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 669, height: 951),
            layout: portrait,
            hasRightPanelContent: false,
            hasVerticalRail: true)
        let portraitCloseDir = TabletShellSlideDirections.resolve(
            metrics: portraitCloseMetrics, isCanvasWidening: false, leftWasDrawer: true)
        XCTAssertEqual(portraitCloseDir.left, .closing)
        XCTAssertEqual(portraitCloseDir.scrim, .closing)

        // Two-column docked left close vs open.
        var twoCol = AdaptiveShellState(usableWidth: 834)
        twoCol.toggleLeftSidebar()
        let leftCloseMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 834, height: 1_194),
            layout: twoCol,
            hasRightPanelContent: false,
            hasVerticalRail: false)
        let leftCloseDir = TabletShellSlideDirections.resolve(
            metrics: leftCloseMetrics, isCanvasWidening: true, leftWasDrawer: false)
        XCTAssertEqual(leftCloseDir.left, .closing)
        XCTAssertEqual(leftCloseDir.canvas, .closing)

        twoCol.toggleLeftSidebar()
        let leftOpenMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 834, height: 1_194),
            layout: twoCol,
            hasRightPanelContent: false,
            hasVerticalRail: false)
        let leftOpenDir = TabletShellSlideDirections.resolve(
            metrics: leftOpenMetrics, isCanvasWidening: false, leftWasDrawer: false)
        XCTAssertEqual(leftOpenDir.left, .opening)
        XCTAssertEqual(leftOpenDir.canvas, .opening)

        // Two-column right open auto-tucks left: all three layers share `.opening`.
        twoCol.setRightPanelOpen(true)
        let rightSwapOpenMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 834, height: 1_194),
            layout: twoCol,
            hasRightPanelContent: true,
            hasVerticalRail: false)
        let rightSwapOpenDir = TabletShellSlideDirections.resolve(
            metrics: rightSwapOpenMetrics, isCanvasWidening: false, leftWasDrawer: false)
        XCTAssertEqual(rightSwapOpenDir.canvas, .opening)
        XCTAssertEqual(rightSwapOpenDir.left, .opening)
        XCTAssertEqual(rightSwapOpenDir.right, .opening)

        // Closing a left drawer over an open docked right panel still uses `.closing`.
        let drawerCloseOverRightDir = TabletShellSlideDirections.resolve(
            metrics: rightSwapOpenMetrics, isCanvasWidening: false, leftWasDrawer: true)
        XCTAssertEqual(drawerCloseOverRightDir.left, .closing)
        XCTAssertEqual(drawerCloseOverRightDir.scrim, .closing)

        // Two-column right close auto-restores left while canvas widens: all three share `.closing`.
        twoCol.setRightPanelOpen(false)
        let rightSwapCloseMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 834, height: 1_194),
            layout: twoCol,
            hasRightPanelContent: false,
            hasVerticalRail: false)
        let rightSwapCloseDir = TabletShellSlideDirections.resolve(
            metrics: rightSwapCloseMetrics, isCanvasWidening: true, leftWasDrawer: false)
        XCTAssertEqual(rightSwapCloseDir.canvas, .closing)
        XCTAssertEqual(rightSwapCloseDir.left, .closing)
        XCTAssertEqual(rightSwapCloseDir.right, .closing)

        // Three-column left close while right stays docked uses `.closing` on left + canvas.
        var threeCol = AdaptiveShellState(usableWidth: 1_376, isRightPanelOpen: true)
        threeCol.toggleLeftSidebar()
        let threeColLeftCloseMetrics = TabletShellLayoutMetrics.resolve(
            containerSize: CGSize(width: 1_376, height: 1_032),
            layout: threeCol,
            hasRightPanelContent: true,
            hasVerticalRail: false)
        let threeColLeftCloseDir = TabletShellSlideDirections.resolve(
            metrics: threeColLeftCloseMetrics, isCanvasWidening: true, leftWasDrawer: false)
        XCTAssertEqual(threeColLeftCloseDir.canvas, .closing)
        XCTAssertEqual(threeColLeftCloseDir.left, .closing)
    }

    @MainActor
    func testPanelSpinnerPauseCoordinatorPausesBeforePresentationPublishesAndAvoidsRedundantFlips() {
        let controller = TabletShellController(usableWidth: 834)
        let coordinator = PanelSpinnerPauseCoordinator()
        coordinator.animationsEnabled = true

        var sawPausedBeforePublish = false
        controller.onWillChangePanelPresentation = { _, next in
            coordinator.beginSlide(duration: .seconds(5))
            coordinator.setLeftHidden(next.leftPresentation == .hidden)
            // Hook must run before `controller.leftPresentation` publishes `.hidden`.
            sawPausedBeforePublish =
                controller.leftPresentation == .docked
                && coordinator.canvas.isPaused
                && coordinator.left.isPaused
        }

        controller.toggleLeftSidebar()
        XCTAssertTrue(sawPausedBeforePublish)
        XCTAssertEqual(controller.leftPresentation, .hidden)
        XCTAssertTrue(coordinator.canvas.isPaused)
        XCTAssertTrue(coordinator.left.isPaused)

        // Ending the slide resumes canvas spinners while hidden left stays paused
        // with zero spurious observation notifications on `left.isPaused`.
        let leftNotified = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = coordinator.left.isPaused
        } onChange: {
            leftNotified.withLock { $0 = true }
        }

        coordinator.endSlide()
        XCTAssertFalse(coordinator.canvas.isPaused)
        XCTAssertTrue(coordinator.left.isPaused)
        XCTAssertFalse(leftNotified.withLock { $0 })

        // Re-opening keeps left paused throughout the slide with zero notifications,
        // then resumes only when the slide ends.
        controller.toggleLeftSidebar()
        XCTAssertTrue(coordinator.canvas.isPaused)
        XCTAssertTrue(coordinator.left.isPaused)
        XCTAssertFalse(leftNotified.withLock { $0 })

        coordinator.endSlide()
        XCTAssertFalse(coordinator.canvas.isPaused)
        XCTAssertFalse(coordinator.left.isPaused)
        XCTAssertTrue(leftNotified.withLock { $0 })
    }

    func testCachedTopicDatesAndBotTimePreserveTimezoneFormatting() throws {
        let utc = try XCTUnwrap(TimeZone(secondsFromGMT: 0))
        let tokyo = try XCTUnwrap(TimeZone(secondsFromGMT: 9 * 3_600))
        // 2026-12-26 22:30:00 UTC -> 2026-12-27 07:30:00 JST.
        let instant: Int64 = 1_798_324_200_000
        let sameYearNow: Int64 = 1_798_330_000_000

        // Repeated calls across alternating zones must not cross-contaminate cached formatters.
        for _ in 0..<3 {
            XCTAssertEqual(TopicDates.card(at: instant, now: sameYearNow, zone: utc), "26 Dec")
            XCTAssertEqual(TopicDates.card(at: instant, now: sameYearNow, zone: tokyo), "27 Dec")
            XCTAssertEqual(TopicDates.cardTimes(first: instant, last: instant + 600_000, zone: utc), "22:30–22:40")
            XCTAssertEqual(TopicDates.cardTimes(first: instant, last: instant + 600_000, zone: tokyo), "07:30–07:40")

            var utcCal = Calendar(identifier: .gregorian)
            utcCal.timeZone = utc
            var tokyoCal = Calendar(identifier: .gregorian)
            tokyoCal.timeZone = tokyo
            XCTAssertEqual(BotTime.past(instant, now: instant, calendar: utcCal), "Today 22:30")
            XCTAssertEqual(BotTime.past(instant, now: instant, calendar: tokyoCal), "Today 07:30")
            let parsed = try XCTUnwrap(Schedule.onceDate("2026-12-26T22:30", calendar: utcCal))
            XCTAssertEqual(Schedule.onceText(parsed, calendar: utcCal), "2026-12-26T22:30")
            XCTAssertEqual(Schedule.onceText(parsed, calendar: tokyoCal), "2026-12-27T07:30")
        }
    }

    // MARK: - Right-panel Artifact lifecycle & fullscreen handoff

    @MainActor
    func testArtifactRightPanelLifecycleDoesNotPolluteWorkspaceReopenTarget() {
        let controller = TabletShellController(usableWidth: 883)  // `.twoColumn` (Duo unfolded landscape)
        let workTarget = RightDetailTarget.botPage(botId: "bot-atlas", page: .work)
        controller.openRightDetail(workTarget)
        XCTAssertEqual(controller.reopenTarget(for: "bot-atlas", needsCount: 0), workTarget)

        let shelf = ArtifactShelf()
        let firstPage = ArtifactPage(kind: .html, title: "Binary search", code: "<h1>v1</h1>", name: "Binary search")
        controller.openArtifact(firstPage, shelf: shelf)

        XCTAssertEqual(controller.rightDetailTarget, .artifact(firstPage))
        XCTAssertTrue(controller.rightDetailTarget?.isArtifact == true)
        XCTAssertEqual(controller.rightDetailTarget?.botId, "")
        XCTAssertTrue(controller.isRightPanelOpen)
        XCTAssertEqual(controller.rightPresentation, .docked)
        XCTAssertEqual(controller.leftPresentation, .hidden)
        XCTAssertTrue(controller.rightArtifactShelf === shelf)
        XCTAssertNil(WorkspaceBoardCard.cardOf(controller.rightDetailTarget))

        // Opening an artifact must NOT overwrite `lastWorkspaceTargetByBot` or be returned by `reopenTarget`.
        XCTAssertEqual(controller.reopenTarget(for: "bot-atlas", needsCount: 0), workTarget)
        XCTAssertEqual(
            TabletShellController.reopenTarget(
                for: "", lastTarget: .artifact(firstPage), needsCount: 1),
            .botPage(botId: "", page: .needsYou))

        // Opening a second artifact replaces the first cleanly.
        let secondPage = ArtifactPage(kind: .svg, title: "Halving", code: "<svg/>")
        controller.openArtifact(secondPage, shelf: shelf)
        XCTAssertEqual(controller.rightDetailTarget, .artifact(secondPage))
        XCTAssertTrue(controller.isRightPanelOpen)

        // Updating viewer state and expanding to fullscreen preserves state & shelf while closing the split card.
        let customState = ArtifactViewerState(showsSource: true, svgBackdrop: .checkerboard, wrapSource: true)
        controller.updateRightArtifactState(customState)
        controller.expandArtifactToFullscreen(page: secondPage, state: customState)

        XCTAssertNil(controller.rightDetailTarget)
        XCTAssertFalse(controller.isRightPanelOpen)
        XCTAssertEqual(controller.leftPresentation, .docked)
        XCTAssertEqual(controller.fullscreenArtifact?.page, secondPage)
        XCTAssertEqual(controller.fullscreenArtifact?.initialState, customState)
        XCTAssertTrue(controller.fullscreenArtifact?.shelf === shelf)
        XCTAssertEqual(controller.fullscreenArtifact?.canCollapseToRightPanel, true)

        // Collapsing back to split view restores the right panel with updated state and preserved shelf.
        let collapsedState = ArtifactViewerState(showsSource: false, svgBackdrop: .dark, wrapSource: false)
        controller.collapseFullscreenArtifact(page: secondPage, state: collapsedState)

        XCTAssertNil(controller.fullscreenArtifact)
        XCTAssertEqual(controller.rightDetailTarget, .artifact(secondPage))
        XCTAssertTrue(controller.isRightPanelOpen)
        XCTAssertEqual(controller.rightArtifactState, collapsedState)
        XCTAssertTrue(controller.rightArtifactShelf === shelf)

        // Closing the right panel clears both target and shelf and restores the docked sidebar.
        controller.closeRightDetail()
        XCTAssertNil(controller.rightDetailTarget)
        XCTAssertNil(controller.rightArtifactShelf)
        XCTAssertFalse(controller.isRightPanelOpen)
        XCTAssertEqual(controller.leftPresentation, .docked)

        // Dismissing an expanded fullscreen artifact keeps the right panel closed.
        controller.openArtifact(firstPage, shelf: shelf)
        controller.expandArtifactToFullscreen(page: firstPage, state: ArtifactViewerState())
        controller.dismissFullscreenArtifact()
        XCTAssertNil(controller.fullscreenArtifact)
        XCTAssertNil(controller.rightDetailTarget)
        XCTAssertFalse(controller.isRightPanelOpen)
    }
}
