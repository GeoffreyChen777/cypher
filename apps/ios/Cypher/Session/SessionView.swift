// Session screen — transcript + status strip + composer (or question panel
// while input is requested, replacing the composer like the desktop). Reading
// marks the chat seen (the synced LWW marker behind the green dot everywhere).
//
// A workspace's own chat is this screen too (pushed as `Route.bot`): its
// avatar and name in the title, its board one tap away (a sheet on the
// phone, the inspector on iPad), what needs you and its shortcuts over the
// composer, and a start screen while it's empty. A hidden thread (a
// workspace's work, routine or peer thread; a memory pass) opens read-only
// under a banner naming what it belongs to (Bots/Chat/).

import SwiftUI

/// Isolates per-chat `ScrollState` instances while `SessionView` stays mounted
/// across same-workspace parallel topic switches. Carries the surviving
/// composer's measured inset boundary (`insetTopGlobalY`) onto each new topic's
/// `ScrollState` on frame 0 (without tripping the 120ms movement delay), and
/// stashes outgoing states so `onChange(of: chatId)` can save scroll anchors
/// without letting a disappearing `TranscriptView` clobber the incoming one.
@MainActor
final class SessionScrollCoordinator {
    /// Strictly monotonic identity for each `TranscriptView` mount so a fast
    /// `A -> B -> A` topic switch never collides with an outgoing `TranscriptView`
    /// that SwiftUI hasn't finished removing yet (which would revive the old view
    /// with a fresh, unwired `ScrollState` and skip `.task` / `settleToBottom()`).
    struct MountID: Hashable {
        let chatId: String
        let generation: UInt64
    }

    private var currentChatId: String?
    private var currentGeneration: UInt64 = 0
    private var current = ScrollState()
    private var retired: [String: ScrollState] = [:]
    private var insetTopGlobalY: CGFloat = 0
    private var keyboardTransitioning = false
    private var keyboardTransitionDeadline: TimeInterval = 0
    private var keyboardTransitionGeneration: UInt64 = 0
    private var keyboardTransitionTimeoutTask: Task<Void, Never>?
    private var statusRowTrailing = false

    var active: ScrollState { current }

    func state(for chatId: String, now: TimeInterval = Date().timeIntervalSinceReferenceDate) -> ScrollState {
        if currentChatId == chatId { return current }
        if let previousId = currentChatId {
            retired[previousId] = current
        }
        currentGeneration &+= 1
        let next = ScrollState()
        next.insetTopGlobalY = insetTopGlobalY
        next.insetTopChangedAt = 0
        if keyboardTransitioning, keyboardTransitionDeadline > 0, now >= keyboardTransitionDeadline {
            keyboardTransitioning = false
            keyboardTransitionDeadline = 0
            keyboardTransitionTimeoutTask?.cancel()
            keyboardTransitionTimeoutTask = nil
        }
        if keyboardTransitioning {
            let remaining =
                keyboardTransitionDeadline > 0
                ? max(0.05, keyboardTransitionDeadline - now)
                : ScrollState.keyboardTransitionTimeout
            next.setKeyboardTransitioning(true, timeout: remaining, now: now, triggerCorrectionOnTimeout: false)
        } else {
            next.setKeyboardTransitioning(false, now: now, triggerCorrectionOnTimeout: false)
        }
        next.statusRowTrailing = statusRowTrailing
        currentChatId = chatId
        current = next
        return next
    }

    func activeTranscript(
        for chatId: String,
        now: TimeInterval = Date().timeIntervalSinceReferenceDate
    ) -> (scroll: ScrollState, mountId: MountID) {
        let scroll = state(for: chatId, now: now)
        return (scroll, MountID(chatId: chatId, generation: currentGeneration))
    }

    func takeStateForSaving(chatId: String) -> ScrollState? {
        if currentChatId == chatId { return current }
        return retired.removeValue(forKey: chatId)
    }

    func updateInsetTop(_ globalY: CGFloat) {
        guard globalY.isFinite else { return }
        let previous = insetTopGlobalY
        insetTopGlobalY = globalY
        current.updateInsetTop(globalY)
        if previous <= 0 || abs(globalY - previous) > 1 {
            current.padSignal.notify()
        }
    }

    func setStatusRowTrailing(_ occupied: Bool) {
        statusRowTrailing = occupied
        if current.statusRowTrailing != occupied {
            current.statusRowTrailing = occupied
        }
    }

    func setKeyboardTransitioning(
        _ transitioning: Bool,
        timeout: TimeInterval = ScrollState.keyboardTransitionTimeout,
        now: TimeInterval = Date().timeIntervalSinceReferenceDate
    ) {
        keyboardTransitionGeneration &+= 1
        let generation = keyboardTransitionGeneration
        keyboardTransitionTimeoutTask?.cancel()
        keyboardTransitionTimeoutTask = nil
        keyboardTransitioning = transitioning
        current.setKeyboardTransitioning(transitioning, timeout: timeout, now: now, triggerCorrectionOnTimeout: false)
        guard transitioning else {
            keyboardTransitionDeadline = 0
            return
        }
        let clampedTimeout = max(0.05, timeout)
        keyboardTransitionDeadline = now + clampedTimeout
        keyboardTransitionTimeoutTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(clampedTimeout))
            guard let self, !Task.isCancelled, self.keyboardTransitionGeneration == generation else { return }
            self.keyboardTransitionTimeoutTask = nil
            guard self.keyboardTransitioning else { return }
            self.keyboardTransitioning = false
            self.keyboardTransitionDeadline = 0
            self.current.setKeyboardTransitioning(false)
            self.current.requestCorrection()
        }
    }

    func scrollToBottomAfterSend() {
        current.scrollToBottomAfterSend()
    }

    /// Resolves the topmost visible entry id from `visibleRowIds` in document
    /// order. User bubble rows use `entry.id`; assistant and system rows use
    /// `"\(entry.id)#..."` (see `TranscriptRowBuilder`).
    nonisolated static func scrollAnchorEntryId(
        entries: [MessageEntry],
        visibleRowIds: [String]
    ) -> String? {
        guard !entries.isEmpty, !visibleRowIds.isEmpty else { return nil }
        let visibleSet = Set(visibleRowIds)
        let visiblePrefixes = Set(
            visibleRowIds.compactMap { rowId -> String? in
                guard let hash = rowId.firstIndex(of: "#") else { return nil }
                return String(rowId[..<hash])
            })
        return entries.first(where: { entry in
            visibleSet.contains(entry.id)
                || visiblePrefixes.contains(entry.id)
                || visibleRowIds.contains(where: { $0.hasPrefix("\(entry.id)#") })
        })?.id
    }
}

/// Isolated geometry carrier for `SessionView` so horizontal width changes
/// (such as toggling a docked tablet/Duo sidebar) never invalidate
/// `SessionView.body`, `topicLead(chat)`, `TranscriptView.body`, or
/// `ComposerView`. Only leaf views that actually depend on width/height read
/// their specific stored properties.
@MainActor
@Observable
private final class SessionLayoutMetrics {
    private(set) var width: CGFloat = 0
    private(set) var height: CGFloat = 0
    private(set) var trailingSafeArea: CGFloat = 0
    private(set) var showTabletQuickButtons = true

    func update(width nextWidth: CGFloat, height nextHeight: CGFloat, trailingSafeArea nextTrailing: CGFloat) {
        if abs(width - nextWidth) > 0.5 {
            width = nextWidth
            let nextShow = nextWidth == 0 || nextWidth >= 540
            if showTabletQuickButtons != nextShow {
                showTabletQuickButtons = nextShow
            }
        }
        if abs(height - nextHeight) > 0.5 {
            height = nextHeight
        }
        if abs(trailingSafeArea - nextTrailing) > 0.5 {
            trailingSafeArea = nextTrailing
        }
    }
}

/// Leaf wrapper isolating `layoutMetrics.showTabletQuickButtons` from
/// `SessionView.body` so docked panel width toggles only re-evaluate the header
/// quick buttons if the 540pt threshold is actually crossed.
private struct TabletSessionQuickButtonsSlot<Content: View>: View {
    let layoutMetrics: SessionLayoutMetrics
    @ViewBuilder var content: Content

    var body: some View {
        if layoutMetrics.showTabletQuickButtons {
            content
        }
    }
}

/// Leaf wrapper isolating `layoutMetrics.width` from `SessionView.body` for
/// `SubagentsAccessory`: when a session has no subagents, `layoutMetrics.width`
/// is not even observed.
private struct SessionSubagentsAccessorySlot: View {
    @Environment(AppModel.self) private var model
    let parent: Chat
    let store: SessionStore
    let layoutMetrics: SessionLayoutMetrics
    let openChild: (String) -> Void

    var body: some View {
        let hasSubagents = !model.subagents(for: parent, store: store, now: nowMs()).isEmpty
        if hasSubagents {
            SubagentsAccessory(
                parent: parent,
                store: store,
                maxWidth: max(130, layoutMetrics.width * 0.5),
                openChild: openChild)
        }
    }
}

struct SessionView: View {
    @Environment(AppModel.self) private var model
    let chatId: String
    @Binding var path: [Route]
    /// The route this screen is in `path` as, when not `.chat(chatId)` (a
    /// workspace's chat is `.bot(id)`).
    var route: Route? = nil
    /// Opens workspace settings above `BotView`'s `.id(chatId)` boundary so
    /// host migration keeps the sheet alive across the topic switch.
    var openBotSettings: ((String) -> Void)? = nil

    /// Reserve room around the native title slot for Back and child-session
    /// actions. A bounded title avoids an unbounded custom title-view proposal.
    private static let headerChromeInset: CGFloat = 170
    /// The same for a workspace's chat, whose trailing group holds two more
    /// buttons (history search, the board).
    private static let workspaceHeaderChromeInset: CGFloat = 274
    /// Horizontal margin when iPhone Duo's right Vertical Bar holds Back and
    /// all trailing toolbar actions, leaving the horizontal nav bar empty.
    private static let verticalRailTitleInset: CGFloat = 24

    /// Isolated view geometry carrier so horizontal panel width changes on
    /// tablet/Duo do not invalidate `SessionView.body` or `TranscriptView`.
    @State private var layoutMetrics = SessionLayoutMetrics()

    /// True on iPhone Duo folded portrait where iOS 27.1+ moves Back and
    /// trailing actions into the right Vertical Bar (reserving trailing safe
    /// area while portrait), leaving the top horizontal bar free for the title.
    private var hasVerticalToolbarRail: Bool {
        layoutMetrics.height > layoutMetrics.width && layoutMetrics.trailingSafeArea >= 40
    }

    /// Per-chat scroll state coordinator; owned here so the surviving composer
    /// inset reports `insetTopGlobalY` while each topic's `TranscriptView` gets
    /// an isolated `ScrollState`.
    @State private var scrollCoordinator = SessionScrollCoordinator()
    @State private var topicLeadMemo = TopicLeadMemo()
    @State private var topicLeadActions = TopicLeadActionBox()
    @State private var controlError: String?
    @State private var commentDrafts = CommentDrafts()
    @State private var connectionRetry = 0
    /// The progress card, opened by tapping the working strip's bar.
    @State private var showingProgress = false
    /// The extension notice dismissed in this view: chat id + its arrival.
    @State private var dismissedNotice: (chat: String, at: Int64)?
    @State private var workspaceDestination: WorkspaceDestination?
    @State private var actions = SessionActions()
    /// The entry a fork / restart is in flight for (its strip button spins).
    @State private var forkingEntry: String?
    @State private var rewindingEntry: String?
    /// The message whose restart waits for the user's confirmation.
    @State private var rewindCandidate: TranscriptEntryContext?
    /// A passing outcome under the status strip ("Conversation restarted…").
    @State private var notice: String?
    @State private var noticeClear: Task<Void, Never>?
    @State private var sideChat: SideChatStore?
    @State private var promotedSideChat: String?
    /// Regular width (iPad) docks Files, Changes and the side chat in an
    /// inspector beside the transcript; compact keeps them in sheets.
    @Environment(\.horizontalSizeClass) private var sizeClass
    /// The iPad split view's columns, for making the inspector room.
    @Environment(\.splitColumns) private var splitColumns
    /// Active tablet shell controller; nil on `.compactStack` and standalone windows.
    @Environment(\.tabletShell) private var tabletShell
    /// Current width-derived shell tier (`.compactStack` on compact phones and standalone windows).
    @Environment(\.adaptiveShellTier) private var shellTier
    /// Extra occlusion clearance beyond safe area (zero on standard iPhone/iPad
    /// and inside `TabletShellView` which already applies it).
    @Environment(\.duoOcclusionInsets) private var duoOcclusionInsets
    /// Active iPhone Duo vertical bar rail geometry (`.none` on iPad).
    @Environment(\.duoVerticalRail) private var duoVerticalRail
    /// Host slot for publishing this session/workspace's primary actions into
    /// iPhone Duo's right Vertical Bar.
    @Environment(\.duoVerticalRailHost) private var verticalRailHost
    /// Where the split layout shows this session's inspector.
    @Environment(\.detailInspector) private var detailInspector
    /// True while hosted inside the tablet/Duo Right Detail Panel (`RightPanelSessionHost`).
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelClose) private var rightPanelClose
    @State private var inspectorShown = false
    @State private var inspectorPane: SessionInspectorPane = .workspace
    /// The inspector hid the sidebar to make room; closing it brings it back.
    @State private var inspectorHidSidebar = false
    /// A workspace's board: the phone's sheet, and the page the iPad's
    /// inspector shows instead of Files and Changes.
    @State private var boardSheet: BoardTarget?
    @State private var boardDocked: BoardTarget?
    /// A session the board asked for, opened once its sheet is gone.
    @State private var openAfterBoard: Route?
    @State private var botSettings: BoardTarget?
    @State private var migratedBot: MigrateBotReply?
    @State private var deletingBot: Bot?
    @State private var confirmNewTopicChat: Chat?
    @State private var showMemorySettings = false
    /// The workspace chat's history search (docs/design/workspace-segments.md §8.3).
    @State private var historyShown = false
    /// Unlock with the recovery passphrase (an encrypted chat with no key
    /// here yet).
    @State private var unlockingKeys = false
    /// "Encrypt this chat" waiting on its one-time explanation.
    @State private var encrypting: Chat?
    /// An entry of the current topic to land on (a search hit or saved anchor),
    /// tagged with its owning `chatId` so topic switches never leak a reveal.
    @State private var scopedReveal: (chatId: String, reveal: TranscriptReveal)?
    @State private var revealToken = 0
    /// Currently published inspector / vertical rail owner ids so dynamic
    /// `chatId` transitions withdraw prior owners cleanly.
    @State private var publishedInspectorOwner: String?
    @State private var publishedRailOwner: String?

    /// Narrower than this beside the inspector, the chat takes the
    /// sidebar's room instead.
    static let minimumChatWidth: CGFloat = 480

    /// True when mounted in the tablet/Duo center canvas (`HomeView.tabletLayout`),
    /// false on `.compactStack`, standalone `SessionWindow`, and inside
    /// `RightDetailHost`'s hosted sessions (`tabletShell == nil`).
    private var usesTabletCanvasHeader: Bool {
        tabletShell != nil && shellTier.isTabletShell
    }

    /// True when mounted as a live workspace session inside `RightPanelSessionHost`
    /// so it renders the unified 48pt `RightPanelHeader` instead of a phone nav bar.
    private var usesRightPanelHeader: Bool {
        hostedInGlassPanel && tabletShell == nil
    }

    /// Workspace main chats on tablet/Duo omit the redundant title bar because
    /// the active workspace already lives in the sidebar's `ContextSwitcher`.
    /// On iPhone Duo every action lives in the right Vertical Bar so the canvas
    /// is completely frameless; on iPad, only compact floating Liquid Glass
    /// action controls overlay the top corners.
    private var usesFramelessWorkspaceCanvas: Bool {
        usesTabletCanvasHeader && workspaceBot != nil && path.count <= 1
    }

    private func parentSession(for chat: Chat) -> Chat? {
        guard let relation = chat.child,
            let parent = model.chat(id: relation.parentChatId),
            parent.id != chat.id, parent.deviceId == chat.deviceId
        else { return nil }
        return parent
    }

    private func setReveal(chatId targetId: String, entryId: String, token: Int? = nil) {
        let nextToken = token ?? (revealToken + 1)
        revealToken = max(revealToken, nextToken)
        scopedReveal = (targetId, TranscriptReveal(entryId: entryId, token: nextToken))
    }

    private func activeReveal(for targetId: String) -> TranscriptReveal? {
        guard let scopedReveal, scopedReveal.chatId == targetId else { return nil }
        return scopedReveal.reveal
    }

    private func applyPendingReveal(_ pending: PendingTranscriptReveal?, for targetId: String? = nil) {
        let resolvedChatId = targetId ?? chatId
        guard let pending, pending.chatId == resolvedChatId else { return }
        if let existing = scopedReveal, existing.chatId == resolvedChatId, existing.reveal.token == pending.token {
            return
        }
        setReveal(chatId: resolvedChatId, entryId: pending.entryId, token: pending.token)
    }

    private func restoreReveal(for targetId: String) {
        if let pending = tabletShell?.pendingReveal, pending.chatId == targetId {
            applyPendingReveal(pending, for: targetId)
        } else if scopedReveal?.chatId == targetId {
            return
        } else if workspaceBot != nil, let savedEntryId = model.topicScrollAnchors[targetId] {
            setReveal(chatId: targetId, entryId: savedEntryId)
        } else {
            scopedReveal = nil
        }
    }

    private func saveScrollAnchor(chatId targetId: String) {
        guard workspaceBot != nil, let savedScroll = scrollCoordinator.takeStateForSaving(chatId: targetId) else {
            return
        }
        if savedScroll.pinned {
            model.topicScrollAnchors[targetId] = nil
            return
        }
        let entries = (model.demo?.sessionStore(for: targetId) ?? model.sessionStores[targetId])?.entries ?? []
        if let entryId = SessionScrollCoordinator.scrollAnchorEntryId(
            entries: entries, visibleRowIds: savedScroll.visibleRowIds)
        {
            model.topicScrollAnchors[targetId] = entryId
        }
    }

    private func handleChatSwitch(from oldId: String, to newId: String) {
        saveScrollAnchor(chatId: oldId)
        model.markSeen(chatId: oldId)
        model.markSeen(chatId: newId)
        workspaceDestination = nil
        controlError = nil
        showingProgress = false
        dismissedNotice = nil
        forkingEntry = nil
        rewindingEntry = nil
        rewindCandidate = nil
        notice = nil
        noticeClear?.cancel()
        noticeClear = nil
        confirmNewTopicChat = nil
        unlockingKeys = false
        encrypting = nil
        endSideChat()
        commentDrafts.reset()
        commentDrafts.bind(to: newId)
        restoreReveal(for: newId)
    }

    private func isFilesDestination(_ destination: WorkspaceDestination?) -> Bool {
        switch destination {
        case .files, .reference: true
        case .changes, .round, nil: false
        }
    }

    private var chat: Chat? { model.chat(id: chatId) }
    private var ownRoute: Route { route ?? .chat(chatId) }
    @Environment(\.scenePhase) private var scenePhase
    /// On screen, frontmost and holding activity newer than the synced seen
    /// marker — a run finishing (or asking) while you watch it.
    private var watchingUnseen: Bool {
        chat?.unseen == true && scenePhase == .active && path.last == ownRoute
    }

    // `body` is split into layers (chrome → sheets → lifecycle) so each
    // type-checks on its own: as one expression it took ~0.9s here, close to
    // what timed out HomeView on CI's older Xcode.
    var body: some View {
        withSheets
            .trackSessionOnScreen(chatId, releaseOnLeave: true)
            .onChange(of: chatId) { oldId, newId in handleChatSwitch(from: oldId, to: newId) }
            // Reading it here reads it everywhere: the marker syncs, the desktop
            // Dock drops it and the Worker clears the other phones' badges. The
            // desktop marks its focused session live the same way.
            .onChange(of: watchingUnseen) { _, watching in
                if watching { model.markSeen(chatId: chatId) }
            }
            .onChange(of: chat?.cwd) { _, _ in workspaceDestination = nil }
            .onChange(of: chat?.deviceId) { _, _ in workspaceDestination = nil }
            .onChange(of: path) { _, routes in
                if routes.last != ownRoute {
                    commentDrafts.reset()
                }
            }
            .onChange(of: model.workspace.map { ObjectIdentifier($0) }) { _, _ in
                workspaceDestination = nil
                // Account/workspace replacement invalidates an in-flight send's
                // annotation snapshot even if the navigation path hasn't changed.
                commentDrafts.reset()
                commentDrafts.bind(to: chatId)
            }
            .onChange(of: workspaceDestination) { _, destination in
                if docked, destination != nil { showInspector(.workspace) }
            }
            .onChange(of: inspectorKey, initial: true) { _, _ in publishInspector() }
            .onChange(of: verticalRailKey, initial: true) { _, _ in publishVerticalRail() }
            .onChange(of: tabletShell?.pendingReveal) { _, pending in
                applyPendingReveal(pending)
            }
            .task(id: boardRequestKey) { await openRequestedBoard() }
            // §3.10: a chat that should be encrypted came without `e2e`;
            // its host, over Noise, says whether it really is plaintext.
            .task(id: encryptionUnconfirmed) {
                if encryptionUnconfirmed, let chat { await model.confirmEncryption(chat) }
            }
            .sheet(isPresented: $unlockingKeys) {
                RecoveryPassphraseSheet(
                    mode: .unlock, keyring: model.config?.e2e,
                    demoOutcome: model.demo != nil ? E2EKeyring.text(.wrongPassphrase) : nil)
            }
            .encryptChatPrompt(
                $encrypting, host: { model.deviceName($0.deviceId) },
                encrypt: { model.data?.requestEncryption(chatId: $0.id) }
            )
            .onAppear {
                publishInspector()
                publishVerticalRail()
                restoreReveal(for: chatId)
            }
            .onDisappear {
                saveScrollAnchor(chatId: chatId)
                if path.last != ownRoute { commentDrafts.reset() }
                // The side chat belongs to this session's screen: it ends
                // when the session leaves the path, not under a cover.
                if !path.contains(ownRoute) { endSideChat() }
                if let owner = publishedInspectorOwner {
                    detailInspector?.withdraw(owner: owner)
                    publishedInspectorOwner = nil
                } else {
                    detailInspector?.withdraw(owner: chatId)
                }
                if let owner = publishedRailOwner {
                    verticalRailHost?.withdraw(owner: owner)
                    publishedRailOwner = nil
                } else {
                    verticalRailHost?.withdraw(owner: verticalRailOwner)
                }
                model.markSeen(chatId: chatId)
            }
    }

    private var chrome: some View {
        let hidesNavBar = usesTabletCanvasHeader || usesRightPanelHeader
        let framelessWorkspace = usesFramelessWorkspaceCanvas
        return VStack(spacing: 0) {
            if usesTabletCanvasHeader, !framelessWorkspace, let tabletShell {
                tabletHeader(shell: tabletShell)
            } else if usesRightPanelHeader {
                rightPanelSessionHeader
            }
            Group {
                if let chat, let store = model.sessionStore(for: chat) {
                    content(chat: chat, store: store)
                        .contentMargins(
                            .top,
                            framelessWorkspace ? 14 : (usesTabletCanvasHeader ? 6 : 0),
                            for: .scrollContent
                        )
                        .onGeometryChange(for: SessionViewMetrics.self) {
                            SessionViewMetrics(
                                width: ($0.size.width * 2).rounded() / 2,
                                height: ($0.size.height * 2).rounded() / 2,
                                trailingSafeArea: ($0.safeAreaInsets.trailing * 2).rounded() / 2)
                        } action: { [layoutMetrics] in
                            layoutMetrics.update(
                                width: $0.width,
                                height: $0.height,
                                trailingSafeArea: $0.trailingSafeArea)
                        }
                } else {
                    VStack(spacing: 12) {
                        CypherPulse()
                        Text("Opening session…")
                            .font(Theme.sans(12))
                            .foregroundStyle(Theme.textFaint)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background {
                        if !hostedInGlassPanel {
                            Theme.bg
                        }
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .overlay(alignment: .top) {
                if framelessWorkspace, !duoVerticalRail.isActive, let tabletShell, let chat, let bot = workspaceBot {
                    framelessWorkspaceControls(chat, bot: bot, shell: tabletShell)
                }
            }
        }
        .navigationTitle(workspaceBot.map(\.name) ?? chat?.displayTitle ?? "Session")  // feeds the back menu
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(.hidden, for: .navigationBar)
        .toolbar(hidesNavBar ? .hidden : .automatic, for: .navigationBar)
        .toolbar {
            if !hidesNavBar, let chat {
                if let bot = workspaceBot {
                    workspaceToolbar(chat, bot: bot)
                } else {
                    sessionToolbar(chat)
                }
            }
        }
    }

    @ViewBuilder
    private var rightPanelSessionHeader: some View {
        RightPanelHeader(
            showBack: path.count > 1,
            onBack: path.count > 1 ? { if path.count > 1 { path.removeLast() } } : nil,
            closeIdentifier: "right-panel-close",
            onClose: rightPanelClose.map { action in { action() } }
        ) {
            if let chat {
                CanvasHeaderTitle(
                    title: chat.displayTitle,
                    subtitle: tabletSessionSubtitle,
                    encryption: model.headerEncryptionBadge(for: chat),
                    encryptionHost: model.deviceName(chat.deviceId))
            } else {
                CanvasHeaderTitle(title: "Session")
            }
        } trailing: {
            if let chat, !chat.isReadOnlyThread {
                RightPanelMenuButton(label: "Session menu", identifier: "session-menu") {
                    sessionMenuItems(chat)
                }
            }
        }
    }

    /// Floating corner Liquid Glass controls for frameless Workspace chats on
    /// iPad (where there is no Duo Vertical Bar).
    private func framelessWorkspaceControls(
        _ chat: Chat, bot: Bot, shell: TabletShellController
    ) -> some View {
        FramelessWorkspaceControlsView(bot: bot, shell: shell) {
            workspaceMenuItems(bot: bot)
        }
    }

    @ViewBuilder
    private func tabletHeader(shell: TabletShellController) -> some View {
        let showBack = path.count > 1
        let parent = chat.flatMap { parentSession(for: $0) }
        TabletCanvasHeader(
            shell: shell,
            showBack: showBack,
            onBack: showBack ? { if path.count > 1 { path.removeLast() } } : nil,
            onReturnToParent: parent.map { parent in
                { path = SessionNavigation.opening(parent.id, in: path) }
            }
        ) {
            if let chat {
                if let bot = workspaceBot {
                    WorkspaceTitle(
                        bot: bot,
                        device: model.deviceName(bot.hostDeviceId),
                        encryption: model.headerEncryptionBadge(for: chat))
                } else {
                    CanvasHeaderTitle(
                        title: chat.displayTitle,
                        subtitle: tabletSessionSubtitle,
                        encryption: model.headerEncryptionBadge(for: chat),
                        encryptionHost: model.deviceName(chat.deviceId))
                }
            } else {
                CanvasHeaderTitle(title: "Session")
            }
        } trailing: {
            if let chat {
                if let bot = workspaceBot {
                    tabletWorkspaceHeaderTrailing(chat, bot: bot, shell: shell)
                } else if !chat.isReadOnlyThread {
                    tabletSessionHeaderTrailing(chat)
                }
            }
        }
    }

    /// Stable owner key for `DuoVerticalRailHost`: workspace screens stay
    /// keyed on `bot.id` so switching open parallel topics never withdraws or
    /// recreates the right vertical rail pill.
    private var verticalRailOwner: String {
        workspaceBot.map { "bot:\($0.id)" } ?? chatId
    }

    /// What the Duo vertical bar rail depends on: republished when the screen
    /// identity or menu actions change. Workspace keys intentionally omit
    /// `chatId`, and panel open/close state + `needs` counts are observed inside
    /// `DuoWorkspaceVerticalRailActionsView` so toggling panels or switching
    /// open parallel topics never recreates the vertical rail glass pill.
    private var verticalRailKey: String {
        if let bot = workspaceBot {
            return [
                "bot", "\(usesTabletCanvasHeader)", "\(duoVerticalRail.isActive)",
                bot.id, "\(bot.paused)",
            ].joined(separator: "|")
        }
        return [
            "chat", "\(usesTabletCanvasHeader)", "\(duoVerticalRail.isActive)", chatId,
            "\(inspectorShown)", "\(inspectorPane)", workspaceDestination?.id ?? "",
            sideChat.map { "\(ObjectIdentifier($0))" } ?? "", "\(chat?.archived ?? false)",
            "\(chat?.isEncrypted ?? false)", "\(chat?.isReadOnlyThread ?? false)",
        ].joined(separator: "|")
    }

    /// Publishes this screen's primary actions into iPhone Duo's right Vertical
    /// Bar when active, or withdraws them on iPad / compact phones.
    private func publishVerticalRail() {
        guard let verticalRailHost else { return }
        let owner = verticalRailOwner
        if let previous = publishedRailOwner, previous != owner {
            verticalRailHost.withdraw(owner: previous)
            publishedRailOwner = nil
        }
        guard usesTabletCanvasHeader, duoVerticalRail.isActive, let chat else {
            verticalRailHost.withdraw(owner: owner)
            publishedRailOwner = nil
            return
        }
        if let bot = workspaceBot, let tabletShell {
            publishedRailOwner = owner
            verticalRailHost.present(
                owner: owner,
                content: AnyView(
                    DuoWorkspaceVerticalRailActionsView(bot: bot, shell: tabletShell) {
                        workspaceMenuItems(bot: bot)
                    }))
        } else if !chat.isReadOnlyThread {
            publishedRailOwner = owner
            verticalRailHost.present(
                owner: owner,
                content: AnyView(duoSessionVerticalRailActions(chat)))
        } else {
            verticalRailHost.withdraw(owner: owner)
            publishedRailOwner = nil
        }
    }

    @ViewBuilder
    private func duoSessionVerticalRailActions(_ chat: Chat) -> some View {
        let filesActive = inspectorShown && inspectorPane == .workspace && isFilesDestination(workspaceDestination)
        let changesActive = inspectorShown && inspectorPane == .workspace && !isFilesDestination(workspaceDestination)
        let sideChatActive = inspectorShown && inspectorPane == .sideChat && sideChat != nil

        DuoVerticalRailIconButton(
            symbol: "folder",
            label: "Files",
            active: filesActive,
            identifier: "header-inspector-files"
        ) {
            if filesActive {
                hideInspector()
            } else {
                workspaceDestination = .files
                showInspector(.workspace)
            }
        }
        DuoVerticalRailIconButton(
            symbol: "plus.forwardslash.minus",
            label: "Changes",
            active: changesActive,
            identifier: "header-inspector-changes"
        ) {
            if changesActive {
                hideInspector()
            } else {
                workspaceDestination = .changes
                showInspector(.workspace)
            }
        }
        if sideChat != nil {
            DuoVerticalRailIconButton(
                symbol: "bubble.left.and.text.bubble.right",
                label: "Side Chat",
                active: sideChatActive,
                identifier: "header-inspector-side-chat"
            ) {
                if sideChatActive {
                    hideInspector()
                } else {
                    showInspector(.sideChat)
                }
            }
        }
        DuoVerticalRailIconButton(
            symbol: "sidebar.trailing",
            label: inspectorShown ? "Hide Inspector" : "Show Inspector",
            active: inspectorShown,
            identifier: "inspector-toggle",
            shortcut: KeyboardShortcut("i", modifiers: [.command, .option])
        ) {
            toggleInspector()
        }
        DuoVerticalRailMenuButton(label: "Session menu", identifier: "workspace-browser") {
            sessionMenuItems(chat)
        }
    }

    @ViewBuilder
    private func tabletWorkspaceHeaderTrailing(_ chat: Chat, bot: Bot, shell: TabletShellController) -> some View {
        TabletWorkspaceHeaderTrailingView(bot: bot, shell: shell) {
            workspaceMenuItems(bot: bot)
        }
    }

    @ViewBuilder
    private func tabletSessionHeaderTrailing(_ chat: Chat) -> some View {
        let filesActive = inspectorShown && inspectorPane == .workspace && isFilesDestination(workspaceDestination)
        let changesActive = inspectorShown && inspectorPane == .workspace && !isFilesDestination(workspaceDestination)
        let sideChatActive = inspectorShown && inspectorPane == .sideChat && sideChat != nil

        TabletSessionQuickButtonsSlot(layoutMetrics: layoutMetrics) {
            CanvasHeaderIconButton(
                symbol: "folder",
                label: "Files",
                active: filesActive,
                identifier: "header-inspector-files"
            ) {
                if filesActive {
                    hideInspector()
                } else {
                    workspaceDestination = .files
                    showInspector(.workspace)
                }
            }
            CanvasHeaderIconButton(
                symbol: "plus.forwardslash.minus",
                label: "Changes",
                active: changesActive,
                identifier: "header-inspector-changes"
            ) {
                if changesActive {
                    hideInspector()
                } else {
                    workspaceDestination = .changes
                    showInspector(.workspace)
                }
            }
        }
        if sideChat != nil {
            CanvasHeaderIconButton(
                symbol: "bubble.left.and.text.bubble.right",
                label: "Side Chat",
                active: sideChatActive,
                identifier: "header-inspector-side-chat"
            ) {
                if sideChatActive {
                    hideInspector()
                } else {
                    showInspector(.sideChat)
                }
            }
        }
        CanvasHeaderIconButton(
            symbol: "sidebar.trailing",
            label: inspectorShown ? "Hide Inspector" : "Show Inspector",
            active: inspectorShown,
            identifier: "inspector-toggle",
            shortcut: KeyboardShortcut("i", modifiers: [.command, .option])
        ) {
            toggleInspector()
        }
        CanvasHeaderMenuButton(label: "Session menu", identifier: "workspace-browser") {
            sessionMenuItems(chat)
        }
    }

    @ViewBuilder
    private func sessionMenuItems(_ chat: Chat) -> some View {
        Button("Files", systemImage: "folder") { workspaceDestination = .files }
        Button("Changes", systemImage: "plus.forwardslash.minus") { workspaceDestination = .changes }
        OpenInNewWindowItem(chatId: chat.id)
        if !chat.isChild {
            Divider()
            Button("Rename…", systemImage: "pencil") { actions.rename(chat) }
            if model.canEncrypt(chat) {
                Button("Encrypt This Chat…", systemImage: "lock") { encrypting = chat }
            } else if chat.encryptRequestedAt != nil, !chat.isEncrypted {
                Button("Cancel Encryption", systemImage: "lock.open") {
                    model.data?.cancelEncryptionRequest(chatId: chat.id)
                }
            }
            if chat.archived {
                Button("Unarchive", systemImage: "tray.and.arrow.up") {
                    model.unarchive(chatId: chat.id)
                }
            } else {
                Button("Archive", systemImage: "archivebox") {
                    model.archive(chatId: chat.id)
                    leave()
                }
            }
            Button("Delete…", systemImage: "trash", role: .destructive) {
                actions.delete(chat)
            }
        }
    }

    private func canControlWorkspace(_ bot: Bot) -> Bool {
        let controllable = model.data?.botChat(bot)?.isControllable ?? true
        return controllable && (model.demo != nil || (model.connected && model.deviceOnline(bot.hostDeviceId)))
    }

    @ViewBuilder
    private func workspaceMenuItems(bot: Bot) -> some View {
        Button("New Topic", systemImage: "arrow.counterclockwise") {
            confirmNewTopicChat = model.focusedTopicChat(for: bot) ?? model.data?.botChat(bot)
        }
        .disabled(!canControlWorkspace(bot))
        Button("Decisions", systemImage: "flag") { openBoard(.decisions(segmentId: nil), botId: bot.id) }
        Divider()
        Button("Activity", systemImage: "waveform.path.ecg") { openBoard(.activity, botId: bot.id) }
        Button("Memory", systemImage: "book.closed") {
            openBoard(.memory(.workspace(botId: bot.id)), botId: bot.id)
        }
        Divider()
        Button(bot.paused ? "Resume" : "Pause", systemImage: bot.paused ? "play" : "pause") {
            setPaused(bot, !bot.paused)
        }
        Button("Settings…", systemImage: "slider.horizontal.3") {
            presentBotSettings(bot.id)
        }
        Divider()
        Button("Delete…", systemImage: "trash", role: .destructive) { deletingBot = bot }
    }

    @ToolbarContentBuilder
    private func sessionToolbar(_ chat: Chat) -> some ToolbarContent {
        // Static, left-aligned session header — model/effort changes
        // moved into the composer's picker chips.
        // Static text belongs in the native title slot. Putting a
        // wide title in topBarLeading makes it a bar-button item that
        // can morph with Back's Liquid Glass background during a pop.
        ToolbarItem(placement: .principal) {
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 2) {
                    Text(chat.displayTitle)
                        .font(Theme.sans(13, weight: .medium))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    EncryptedHeaderMark(
                        badge: model.headerEncryptionBadge(for: chat), host: model.deviceName(chat.deviceId))
                }
                if let subtitle {
                    Text(subtitle)
                        .font(Theme.sans(10.5))
                        .foregroundStyle(Theme.textMuted.opacity(0.6))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            .clearsHiddenSidebarButton(splitColumns)
            // Keep the title bounded without creating a leading
            // bar-button container or changing native Back behavior.
            .frame(
                width: max(
                    140,
                    layoutMetrics.width
                        - (hasVerticalToolbarRail ? Self.verticalRailTitleInset : Self.headerChromeInset)),
                alignment: .leading)
        }
        // Bare text on the bar, not a glass capsule.
        .sharedBackgroundVisibility(.hidden)
        .duoAxisBehavior(.horizontalOnly)
        if docked, !chat.isReadOnlyThread {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    toggleInspector()
                } label: {
                    Image(systemName: "sidebar.trailing")
                }
                .keyboardShortcut("i", modifiers: [.command, .option])
                .accessibilityLabel(inspectorShown ? "Hide Inspector" : "Show Inspector")
                .accessibilityIdentifier("inspector-toggle")
            }
            .duoAxisBehavior(.verticalPreferred)
        }
        // A hidden thread is the workspace's own: nothing here applies.
        if !chat.isReadOnlyThread {
            ToolbarItem(placement: .topBarTrailing) {
                Menu {
                    sessionMenuItems(chat)
                } label: {
                    Image(systemName: "ellipsis")
                }
                .accessibilityLabel("Session menu")
                .accessibilityIdentifier("workspace-browser")
            }
            .duoAxisBehavior(.verticalPreferred)
        }
        if let parent = parentSession(for: chat) {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    path = SessionNavigation.opening(parent.id, in: path)
                } label: {
                    Image(systemName: "arrow.turn.up.left")
                }
                .accessibilityLabel("Return to parent session")
            }
            .duoAxisBehavior(.verticalPreferred)
        }
    }

    /// §3.10's suspect chat on screen, until its host confirms it.
    private var encryptionUnconfirmed: Bool {
        guard let chat, !chat.isEncrypted, let keyring = model.config?.e2e else { return false }
        return keyring.downgradeSuspect(chat)
    }

    // MARK: Workspace

    /// The workspace this screen is the chat of; nil in any other session.
    private var workspaceBot: Bot? {
        guard let chat, chat.isWorkspaceChat else { return nil }
        return model.data?.bot(of: chat)
    }

    @ToolbarContentBuilder
    private func workspaceToolbar(_ chat: Chat, bot: Bot) -> some ToolbarContent {
        ToolbarItem(placement: .principal) {
            let topicContext = model.data?.topicContext(chatId: chat.id, botId: bot.id)
            let openCount = model.data?.allOpenTopics(of: bot.id).count ?? 0
            WorkspaceTitle(
                bot: bot, device: model.deviceName(bot.hostDeviceId),
                encryption: model.headerEncryptionBadge(for: chat),
                topicTitle: openCount > 1 ? topicContext?.topicTitle : nil
            )
            // The avatar's tile reads as part of Back without a gap as
            // wide as a session title's.
            .padding(.leading, 4)
            .clearsHiddenSidebarButton(splitColumns)
            // Two buttons trail it (the board, the menu): a session's
            // inset would have the bar push the title onto Back. On Duo folded
            // portrait, all four buttons live in the right Vertical Bar.
            .frame(
                width: max(
                    140,
                    layoutMetrics.width
                        - (hasVerticalToolbarRail ? Self.verticalRailTitleInset : Self.workspaceHeaderChromeInset)),
                alignment: .leading)
        }
        .sharedBackgroundVisibility(.hidden)
        .duoAxisBehavior(.horizontalOnly)
        let needs = model.data?.needsYouCount(botId: bot.id) ?? 0
        ToolbarItem(placement: .topBarTrailing) {
            Button {
                historyShown = true
            } label: {
                Image(systemName: "magnifyingglass")
            }
            .keyboardShortcut("f", modifiers: [.command, .shift])
            .accessibilityLabel("Search History")
            .accessibilityIdentifier("workspace-history")
        }
        .duoAxisBehavior(.verticalPreferred)
        ToolbarItem(placement: .topBarTrailing) {
            Button {
                if docked, boardDocked != nil, inspectorShown {
                    hideInspector()
                } else {
                    openBoard(.overview, botId: bot.id)
                }
            } label: {
                Image(systemName: docked ? "sidebar.trailing" : "square.grid.2x2")
            }
            .badge(needs > 0 ? needs : 0)
            .keyboardShortcut("i", modifiers: [.command, .option])
            .accessibilityLabel("Overview")
            .accessibilityValue(needs > 0 ? WorkspaceChatText.needsYou(needs) : "")
            .accessibilityIdentifier("workspace-board")
        }
        .duoAxisBehavior(.verticalPreferred)
        ToolbarItem(placement: .topBarTrailing) {
            Menu {
                workspaceMenuItems(bot: bot)
            } label: {
                Image(systemName: "ellipsis")
            }
            .accessibilityLabel("Workspace menu")
            .accessibilityIdentifier("workspace-menu")
        }
        .duoAxisBehavior(.verticalPreferred)
    }

    /// Opens a workspace's board at `page`: the right detail panel on tablet
    /// tiers (never `BotOverviewPage`), the inspector in standalone iPad
    /// windows, or a sheet on compact phones.
    private func openBoard(_ page: BotPage, botId: String) {
        if usesTabletCanvasHeader, let tabletShell {
            let effectivePage: BotPage =
                if page == .overview {
                    (model.data?.needsYouCount(botId: botId) ?? 0) > 0 ? .needsYou : .activity
                } else {
                    page
                }
            tabletShell.openRightDetail(.botPage(botId: botId, page: effectivePage))
            return
        }
        let target = BoardTarget(botId: botId, page: page)
        if docked {
            boardDocked = target
            showInspector(.workspace)
        } else {
            boardSheet = target
        }
    }

    /// Opens a session: on tablet/Duo, routes workspace-started sessions &
    /// hidden threads to `RightDetailHost` and regular sessions / other
    /// workspaces to the center canvas. On phones, pushes onto this path.
    private func openChat(_ id: String) {
        if let bot = workspaceBot,
            model.data?.allOpenTopics(of: bot.id).contains(where: { $0.chatId == id }) == true
        {
            model.selectWorkspaceTopic(botId: bot.id, chatId: id)
            boardSheet = nil
            return
        }
        if usesTabletCanvasHeader, let tabletShell {
            let action = TabletChatOpenAction.resolve(
                chat: model.chat(id: id),
                chatId: id,
                activeBotId: workspaceBot?.id,
                activeBotChatId: workspaceBot.map { model.focusedTopicChatId(for: $0) },
                startedByWorkBotId: model.data?.startedBy(chatId: id)?.work.botId)
            switch action {
            case .focusCurrentWorkspaceChat:
                return
            case .openWorkspaceInCanvas(let botId):
                if let onOpenRoute = tabletShell.onOpenRoute {
                    onOpenRoute(.bot(botId))
                } else {
                    openRoute(.bot(botId))
                }
            case .openInRightPanel(let target):
                tabletShell.openRightDetail(target)
            case .openSessionInCanvas(let targetId):
                if let onOpenRoute = tabletShell.onOpenRoute {
                    onOpenRoute(.chat(targetId))
                } else {
                    openRoute(.chat(targetId))
                }
            }
            return
        }
        guard id != chatId else {
            boardSheet = nil
            return
        }
        let target =
            model.chat(id: id).flatMap { chat in
                chat.isWorkspaceChat ? chat.bot.map { Route.bot($0.botId) } : nil
            } ?? .chat(id)
        openRoute(target)
    }

    /// Opens a route on this screen's path (a project from the board);
    /// from the board's sheet, once the sheet is gone.
    private func openRoute(_ target: Route) {
        if boardSheet != nil {
            openAfterBoard = target
            boardSheet = nil
            return
        }
        guard target != ownRoute else { return }
        if let ix = path.lastIndex(of: target) {
            path = Array(path.prefix(ix + 1))
        } else {
            path.append(target)
        }
    }

    private func setPaused(_ bot: Bot, _ paused: Bool) {
        Task { @MainActor in
            do {
                try await model.workspaceData().setBotPaused(botId: bot.id, paused: paused)
                controlError = nil
            } catch {
                controlError = error.localizedDescription
            }
        }
    }

    /// What tapping a hidden thread's banner opens: its item's board page,
    /// or Memory settings for a pass outside any workspace.
    private func originAction(_ origin: ThreadOrigin) -> (() -> Void)? {
        if let botId = origin.botId, let page = origin.page {
            return { openBoard(page, botId: botId) }
        }
        if origin.memory != nil { return { showMemorySettings = true } }
        return nil
    }

    /// Opens workspace settings via `BotView` when hosted there (keeping the
    /// sheet alive across host migration), falling back to a local sheet.
    private func presentBotSettings(_ botId: String) {
        if let openBotSettings {
            openBotSettings(botId)
        } else {
            botSettings = BoardTarget(botId: botId, page: .overview)
        }
    }

    private func workspaceStart(_ bot: Bot, chat: Chat, store: SessionStore) -> some View {
        let spaces = model.data.map { $0.grantedSpaces(of: bot) } ?? []
        return WorkspaceStartView(
            bot: bot, device: model.deviceName(bot.hostDeviceId),
            access: WorkspaceChatText.accessSummary(bot) { id in
                model.spaces.first { $0.id == id }?.displayName
            },
            suggestions: WorkspaceChatText.suggestions(firstProject: spaces.first?.displayName),
            ask: { question in
                controlError = sendRequest(question, chat: chat, store: store) ? nil : "Couldn't send. Please retry."
            },
            openSettings: { presentBotSettings(bot.id) })
    }

    private func newTopicCanvas(_ bot: Bot, chat: Chat, store: SessionStore) -> some View {
        let records = model.botRecords
        let info = NewTopicCanvasInfo.make(
            botId: bot.id,
            chatId: chat.id,
            segments: records.segments,
            decisions: records.decisions,
            entries: store.entries)
        return NewTopicCanvasView(
            bot: bot,
            chatId: chat.id,
            info: info,
            loadDigest: { targetChatId in
                try await model.workspaceData().topicDigest(bot: bot, chatId: targetChatId)
            },
            openHistory: { openBoard(.history, botId: bot.id) },
            openPreviousTopic: { segment in openBoard(.topic(segment.id), botId: bot.id) })
    }

    private func deleteBot(_ bot: Bot) {
        Task { @MainActor in
            do {
                try await model.workspaceData().deleteBot(botId: bot.id)
                leave()
            } catch {
                controlError = error.localizedDescription
            }
        }
    }

    /// New Topic: opens a parallel topic via `OpenWorkspaceTopic` (focusing it
    /// immediately), keeping existing open topics intact.
    private func newTopic(_ chat: Chat) {
        guard let botId = chat.bot?.botId else { return }
        Task { @MainActor in
            do {
                _ = try await model.openWorkspaceTopic(botId: botId)
                controlError = nil
            } catch {
                controlError = (error as? BotActionError)?.message ?? error.localizedDescription
            }
        }
    }

    /// The earlier topics above this workspace chat's current one, and what
    /// their cards do; nil outside a workspace's own chat. Memoized across
    /// body passes and open-topic switches via `topicLeadMemo` + stable
    /// `topicLeadActions` so `TranscriptView`'s environment stays `Equatable`.
    private func topicLead(_ chat: Chat, store: SessionStore) -> TopicLeadContext? {
        guard let bot = workspaceBot else { return nil }
        let records = model.botRecords
        topicLeadActions.open = { segment in openBoard(.topic(segment.id), botId: bot.id) }
        topicLeadActions.retry = { segmentId in
            Task {
                do {
                    try await model.workspaceData().retryTopicSummary(botId: bot.id, segmentId: segmentId)
                } catch {
                    controlError = error.localizedDescription
                }
            }
        }
        topicLeadActions.digest = { chatId in try await model.workspaceData().topicDigest(bot: bot, chatId: chatId) }
        let resolved = topicLeadMemo.resolve(
            botId: bot.id,
            chatId: chat.id,
            segments: records.segments,
            decisions: records.decisions,
            recordsVersion: model.data?.topicLeadVersion,
            currentPost: Topics.openingPost(store.entries, chatId: chat.id))
        guard !resolved.items.isEmpty else { return nil }
        return TopicLeadContext(items: resolved.items, actions: topicLeadActions, cacheToken: resolved.token)
    }

    /// A history hit: the current (or another open) topic scrolls to it, an earlier one opens.
    private func land(_ jump: TopicJump, bot: Bot) {
        if jump.current {
            if !jump.entryId.isEmpty {
                setReveal(chatId: jump.chatId, entryId: jump.entryId)
            }
            if jump.chatId != chatId {
                model.selectWorkspaceTopic(botId: bot.id, chatId: jump.chatId)
            }
        } else {
            openBoard(.topic(jump.segmentId, entryId: jump.entryId.isEmpty ? nil : jump.entryId), botId: bot.id)
        }
    }

    /// Sends a request into the chat as if typed (a shortcut, a suggested
    /// question); the composer's draft stays. A live run takes it as a
    /// steer, as the composer would.
    private func sendRequest(_ text: String, chat: Chat, store: SessionStore) -> Bool {
        let queued = model.sendChatRequest(text, chat: chat, store: store)
        if queued {
            scrollCoordinator.scrollToBottomAfterSend()
        }
        return queued
    }

    /// What `openRequestedBoard` waits on: a request, this workspace and
    /// whether its screen is frontmost.
    private var boardRequestKey: String {
        let request = model.notifications.pendingBoard?.id.uuidString ?? ""
        return "\(request)|\(workspaceBot?.id ?? "")|\(path.last == ownRoute)"
    }

    /// A tapped workspace notice's board page (`NotificationBoardRequest`):
    /// opened once this workspace's screen is frontmost and its push has
    /// settled (a sheet presented mid-transition is dropped).
    private func openRequestedBoard() async {
        guard let request = model.notifications.pendingBoard, let bot = workspaceBot, request.botId == bot.id,
            path.last == ownRoute
        else { return }
        try? await Task.sleep(for: .milliseconds(700))
        guard !Task.isCancelled, model.notifications.pendingBoard?.id == request.id, path.last == ownRoute
        else { return }
        model.notifications.pendingBoard = nil
        guard !request.expired() else { return }
        openBoard(request.page, botId: bot.id)
    }

    /// Launch rig: `-sheet board[:<spec>]` opens the workspace's board
    /// there (`BotPage(launchSpec:botId:)`; `needsYou` is `needs`) and
    /// `-sheet bot-settings` its settings, once the push has settled (a
    /// sheet presented mid-transition is dropped).
    private func applyWorkspaceLaunchSheet() async {
        guard model.demo != nil, let bot = workspaceBot, let sheet = model.launchSheet else { return }
        let spec =
            sheet == "board" ? "board:overview" : sheet.replacingOccurrences(of: "board:needsYou", with: "board:needs")
        if sheet == "bot-settings" {
            if !usesTabletCanvasHeader {
                try? await Task.sleep(for: .milliseconds(700))
                guard !Task.isCancelled, model.launchSheet == sheet else { return }
            }
            model.launchSheet = nil
            presentBotSettings(bot.id)
        } else if let page = BotPage(launchSpec: spec, botId: bot.id) {
            if !usesTabletCanvasHeader {
                try? await Task.sleep(for: .milliseconds(700))
                guard !Task.isCancelled, model.launchSheet == sheet else { return }
            }
            model.launchSheet = nil
            openBoard(page, botId: bot.id)
        }
    }

    private var withSheets: some View {
        chrome
            .onAppear {
                commentDrafts.bind(to: chatId)
                model.markSeen(chatId: chatId)
                if model.demo != nil, let destination = WorkspaceDestination(rawValue: model.launchSheet ?? "") {
                    model.launchSheet = nil
                    workspaceDestination = destination
                }
                // `-sheet round[:path]` opens the session's last recorded
                // round, `-sheet reference:path:12` a file as a chip would.
                if model.demo != nil, let sheet = model.launchSheet, let chat {
                    if sheet == "round" || sheet.hasPrefix("round:"),
                        let changes = model.sessionStore(for: chat)?.entries.last(where: { $0.turnChanges != nil })?
                            .turnChanges
                    {
                        model.launchSheet = nil
                        workspaceDestination = .round(
                            changes, focus: sheet.hasPrefix("round:") ? String(sheet.dropFirst(6)) : nil)
                    } else if sheet.hasPrefix("reference:"), let ref = FileReference.detect(String(sheet.dropFirst(10)))
                    {
                        model.launchSheet = nil
                        workspaceDestination = .reference(WorkspaceReference(path: ref.path, lines: ref.lines))
                    }
                }
                if model.demo != nil, model.launchSheet == "comment" || model.launchSheet == "comments" {
                    let showList = model.launchSheet == "comments"
                    model.launchSheet = nil
                    commentDrafts.begin(quote: "The transcript stays glued to the bottom until you scroll up.")
                    if showList, let source = commentDrafts.editor {
                        _ = commentDrafts.save(
                            source: source, quote: source.text,
                            comment: "Explain what happens when the keyboard opens.")
                        commentDrafts.showList()
                    }
                }
            }
            .sessionActionPrompts(actions) { _ in leave() }
            .modifier(workspaceSheets)
            .environment(\.transcriptSelectionActions, chat.map(selectionActions))
            .environment(\.transcriptMessageActions, chat.map(messageActions))
            // File chips, file links and a round's changed files open here.
            .environment(\.openWorkspace, chat.map { _ in { workspaceDestination = $0 } })
            .environment(\.fileReferenceContext, chat.map(referenceContext))
            .environment(\.fileReferenceSnippet, chat.map(referenceSnippet))
            .environment(\.transcriptImageFiles, chat.map(imageFiles))
            .environment(\.transcriptGitRefs, chat.flatMap(gitRefs))
            .confirmationDialog(
                "Restart from here?",
                isPresented: Binding(
                    get: { rewindCandidate != nil },
                    set: { if !$0 { rewindCandidate = nil } }),
                titleVisibility: .visible,
                presenting: rewindCandidate
            ) { entry in
                Button("Restart from Here", role: .destructive) {
                    if let chat { rewind(chat, at: entry) }
                }
            } message: { entry in
                Text(rewindWarning(for: entry))
            }
            .confirmationDialog(
                "Start a new topic?",
                isPresented: Binding(
                    get: { confirmNewTopicChat != nil },
                    set: { if !$0 { confirmNewTopicChat = nil } }),
                titleVisibility: .visible,
                presenting: confirmNewTopicChat
            ) { chat in
                Button("New Topic") {
                    newTopic(chat)
                }
            } message: { _ in
                Text("Open a new parallel topic in this workspace.")
            }
            .sheet(
                item: Binding(
                    get: { docked ? nil : sideChat },
                    set: { if !docked, $0 == nil { endSideChat() } }),
                onDismiss: {
                    // Navigate once the sheet is gone: a path change during its
                    // dismissal can be dropped.
                    if let chatId = promotedSideChat {
                        promotedSideChat = nil
                        path = SessionNavigation.opening(chatId, in: path)
                    }
                }
            ) { store in
                SideChatSheet(store: store) { chatId in
                    promotedSideChat = chatId
                }
            }
            .environment(\.commentDrafts, chat?.isControllable == true ? commentDrafts : nil)
            .sheet(isPresented: $historyShown) {
                if let bot = workspaceBot {
                    HistorySearchView(
                        bot: bot,
                        onOpenWork: { workId in
                            historyShown = false
                            Task { @MainActor in
                                try? await Task.sleep(for: .milliseconds(350))
                                openBoard(.workItem(workId), botId: bot.id)
                            }
                        }
                    ) { jump in
                        // Once the search is gone: a board sheet can't rise
                        // while it is still dismissing.
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(400))
                            land(jump, bot: bot)
                        }
                    }
                }
            }
            .sheet(
                isPresented: Binding(
                    get: { commentDrafts.presented && commentDrafts.presenter == .session },
                    set: { commentDrafts.presented = $0 })
            ) {
                CommentsPanel(drafts: commentDrafts)
            }
            .sheet(
                item: Binding(
                    get: { docked ? nil : workspaceDestination },
                    set: { if !docked { workspaceDestination = $0 } })
            ) { destination in
                if let chat {
                    WorkspaceBrowserView(
                        model: model, chat: chat, destination: destination,
                        // Selections in a diff or a file comment like the
                        // transcript's, on a session the phone drives.
                        drafts: chat.isControllable ? commentDrafts : nil)
                }
            }
    }

    /// The workspace's sheets and prompts, and what its transcript cards
    /// reach: sessions open on this path, a plan's Edit fills the composer.
    private var workspaceSheets: WorkspaceChatSheets {
        WorkspaceChatSheets(
            boardSheet: $boardSheet, botSettings: $botSettings, deletingBot: $deletingBot,
            showMemorySettings: $showMemorySettings,
            memoryCards: chat?.isBotChat == true ? model.botRecords.memoryCardIds : [],
            planCalls: chat?.isBotChat == true ? model.botRecords.planCallIds : [],
            openChat: { openChat($0) },
            openPage: workspaceBot.map { bot in { page in openBoard(page, botId: bot.id) } },
            openRoute: { openRoute($0) },
            seedComposer: { [model, chatId] in model.offerDraft($0, chatId: chatId) },
            boardDismissed: {
                if let route = openAfterBoard {
                    openAfterBoard = nil
                    openRoute(route)
                }
            },
            delete: deleteBot,
            deleted: leave,
            migrated: { reply in
                migratedBot = reply
                if let draft = TopicDraftCarry.shared.take(botId: reply.bot.id, from: reply.previousChatId) {
                    model.offerDraft(draft, chatId: reply.newChatId)
                }
            },
            settingsDismissed: {
                guard let reply = migratedBot else { return }
                migratedBot = nil
                path = SessionNavigation.replacingMigratedChat(
                    from: reply.previousChatId, toBotId: reply.bot.id, in: path)
            },
            launch: applyWorkspaceLaunchSheet)
    }

    // MARK: Inspector (tablet & iPad)

    /// Docked into the tablet shell's right panel (all non-compact tiers) or
    /// standalone `SessionWindow`'s regular-width inspector; compact stack
    /// keeps sheets.
    private var docked: Bool {
        if tabletShell != nil { return shellTier.isTabletShell }
        return detailInspector != nil && sizeClass == .regular
    }

    /// What the published panel depends on: republished when it changes.
    private var inspectorKey: String {
        [
            chatId, "\(docked)", "\(inspectorShown)", "\(inspectorPane)",
            sideChat.map { "\(ObjectIdentifier($0))" } ?? "", workspaceDestination?.id ?? "",
            chat?.deviceId ?? "", chat?.cwd ?? "", chat?.config?.harness ?? "", boardDocked?.id ?? "",
        ].joined(separator: "|")
    }

    /// Hand the panel to the split layout's inspector, or take it down.
    private func publishInspector() {
        guard let detailInspector else { return }
        if let previous = publishedInspectorOwner, previous != chatId {
            detailInspector.withdraw(owner: previous)
            publishedInspectorOwner = nil
        }
        guard docked, inspectorShown, let chat else {
            detailInspector.withdraw(owner: chatId)
            publishedInspectorOwner = nil
            return
        }
        // On tablet/Duo tiers, workspace details are owned exclusively by
        // `RightDetailHost` via `tabletShell.rightDetailTarget` (never `boardDocked`).
        if usesTabletCanvasHeader {
            guard workspaceBot == nil else {
                detailInspector.withdraw(owner: chatId)
                publishedInspectorOwner = nil
                return
            }
        } else if let board = boardDocked {
            // Standalone `SessionWindow` fallback when a workspace board docks.
            let panel = BotBoard(
                botId: board.botId, initial: board.page, openChat: { openChat($0) }, close: hideInspector
            )
            .id(board.id)
            .background(Theme.surface.ignoresSafeArea())
            // As wide as the Files inspector: the board's rows need it.
            .inspectorColumnWidth(min: 320, ideal: SessionInspector.idealWidth, max: 560)
            .environment(\.openBotChat, { openChat($0) })
            .environment(\.openBotRoute, { openRoute($0) })
            publishedInspectorOwner = chatId
            detailInspector.present(owner: chatId, content: AnyView(panel), onHide: hideInspector)
            return
        }
        let panel = SessionInspector(
            chat: chat, destination: $workspaceDestination, pane: $inspectorPane,
            sideChat: sideChat,
            drafts: chat.isControllable ? commentDrafts : nil,
            close: hideInspector, closeSideChat: endSideChat
        ) { chatId in
            endSideChat()
            path = SessionNavigation.opening(chatId, in: path)
        }
        publishedInspectorOwner = chatId
        detailInspector.present(owner: chatId, content: AnyView(panel), onHide: hideInspector)
    }

    private func showInspector(_ pane: SessionInspectorPane) {
        inspectorPane = pane
        guard !inspectorShown else { return }
        // Measured before it opens: the chat's whole width (unknown, 0,
        // before the first layout — leave the sidebar then).
        if let splitColumns, splitColumns.wrappedValue != .detailOnly, layoutMetrics.width > 0,
            layoutMetrics.width - SessionInspector.idealWidth < Self.minimumChatWidth
        {
            splitColumns.wrappedValue = .detailOnly
            inspectorHidSidebar = true
        }
        inspectorShown = true
    }

    private func hideInspector() {
        inspectorShown = false
        workspaceDestination = nil
        boardDocked = nil
        if inspectorHidSidebar {
            inspectorHidSidebar = false
            splitColumns?.wrappedValue = .all
        }
    }

    private func toggleInspector() {
        if inspectorShown {
            hideInspector()
        } else if sideChat != nil, inspectorPane == .sideChat {
            showInspector(.sideChat)
        } else {
            if workspaceDestination == nil { workspaceDestination = .changes }
            showInspector(.workspace)
        }
    }

    /// Start a side chat on a selection, replacing (and ending) any other.
    private func startSideChat(_ store: SideChatStore?) {
        endSideChat()
        sideChat = store
        if docked, store != nil { showInspector(.sideChat) }
    }

    /// End the side chat: closing discards it on the host (a no-op once
    /// it's a chat). The inspector falls back to Files / Changes, or hides
    /// when the side chat was all it showed.
    private func endSideChat() {
        guard let store = sideChat else { return }
        sideChat = nil
        store.close()
        if inspectorPane == .sideChat {
            inspectorPane = .workspace
            if inspectorShown, workspaceDestination == nil { hideInspector() }
        }
    }

    /// The paths a reply cites, for reading a bare name in it.
    private func referenceContext(_ chat: Chat) -> (String) -> [String] {
        { [model] entryId in
            TranscriptFileLinks.citedPaths(in: model.sessionStore(for: chat)?.entries.first { $0.id == entryId })
        }
    }

    /// A reference's cited lines, read from this chat's checkout.
    private func referenceSnippet(_ chat: Chat) -> (WorkspaceReference) async throws -> FileReferenceSnippet {
        { [model] reference in
            try await WorkspaceBrowserSession(model: model, chat: chat).snippet(reference)
        }
    }

    /// Where the transcript's images read local files: this chat's folders
    /// on its host, plus session-scoped read-only folder grants in live sessions.
    private func imageFiles(_ chat: Chat) -> TranscriptImageFiles {
        let scope = "\(chat.deviceId)\u{1}\(chat.id)\u{1}\(chat.cwd ?? "")"
        let canGrant = model.demo == nil && !(chat.cwd ?? "").isEmpty
        var grantReadRoot: (@MainActor (String) async throws -> [WorkspaceBrowserSession.FileRoot])? = nil
        if canGrant {
            grantReadRoot = { [model] path in
                let roots = try await WorkspaceBrowserSession(model: model, chat: chat).grantReadRoot(path: path)
                ImageLoader.shared.forgetOutside(scope: scope)
                FilePreviewLoader.shared.forgetOutside(scope: scope)
                return roots
            }
        }
        return TranscriptImageFiles(
            scope: scope,
            context: { [model] in await WorkspaceBrowserSession(model: model, chat: chat).imageContext() },
            read: { [model] candidate in
                try await WorkspaceBrowserSession(model: model, chat: chat).imageBytes(candidate)
            },
            preview: { [model] candidate, limit, head in
                try await WorkspaceBrowserSession(model: model, chat: chat).previewBytes(
                    candidate, limit: limit, head: head)
            },
            grantReadRoot: grantReadRoot)
    }

    /// Where a reply's pull request, issue and commit refs resolve: on the
    /// chat's host, against its git checkout. None for a chat without one,
    /// whose `#12` or hex word means nothing.
    private func gitRefs(_ chat: Chat) -> TranscriptGitRefs? {
        let checkout = chat.branch != nil || chat.checkoutId != nil || model.space(for: chat)?.gitDetected == true
        guard checkout else { return nil }
        let demo = model.demo != nil
        return TranscriptGitRefs(
            scope: "\(chat.deviceId)\u{1}\(chat.id)",
            resolve: { [model] ref in
                if demo { return DemoDataset.gitRefResolution(ref) }
                guard let workspace = model.workspace else { throw RelayError.notConnected }
                return try await workspace.resolveGitRef(deviceId: chat.deviceId, chatId: chat.id, ref: ref)
            })
    }

    /// Fork and Side Chat on a selection — only what this session can do
    /// right now (transcript.rs fork_gate: a forkable root chat, not mid-run,
    /// host reachable; side chats need a reachable Pi host too: a side chat
    /// of a native Claude chat is not something its host runs yet).
    private func selectionActions(for chat: Chat) -> TranscriptSelectionActions {
        let reachable = model.demo != nil || (model.connected && model.deviceOnline(chat.deviceId))
        guard chat.isForkable, reachable else { return TranscriptSelectionActions() }
        let canFork = !chat.isChild && !runLive(chat: chat) && forkingEntry == nil
        let sideChat: ((TranscriptEntryContext, String) -> Void)? =
            chat.config?.harness == "pi"
            ? { entry, quote in
                startSideChat(model.sideChat(parent: chat, quote: quote, anchorEntryId: entry.entryId))
            } : nil
        return TranscriptSelectionActions(
            fork: canFork ? { entry in fork(chat, at: entry) } : nil, sideChat: sideChat)
    }

    /// The message strips' fork and restart, gated like the desktop's
    /// (transcript.rs `fork_gate` / `rewind_gate`, same order and wording).
    private func messageActions(for chat: Chat) -> TranscriptMessageActions {
        let live = runLive(chat: chat)
        func blocked(_ forked: String, _ finish: String) -> String? {
            if model.demo == nil, !model.connected { return "Not connected." }
            if chat.isChild { return "Subagent chats can't be \(forked)." }
            if !chat.isForkable { return "Chats of a retired agent can't be \(forked)." }
            if live {
                return "Wait for the chat to finish before \(finish)."
            }
            if model.demo == nil, !model.deviceOnline(chat.deviceId) {
                return "The device hosting this chat is offline."
            }
            if forkingEntry != nil || rewindingEntry != nil {
                return "Wait for the current fork or restart to finish."
            }
            return nil
        }
        return TranscriptMessageActions(
            forkBlocked: blocked("forked", "forking"),
            rewindBlocked: blocked("restarted from a message", "restarting it"),
            forking: forkingEntry,
            rewinding: rewindingEntry,
            fork: { entry in fork(chat, at: entry) },
            rewind: { entry in rewindCandidate = entry })
    }

    /// What the confirming tap deletes — named, since it's permanent
    /// (gates.rs `rewind_tooltip`, armed).
    private func rewindWarning(for entry: TranscriptEntryContext) -> String {
        let entries = chat.flatMap { model.sessionStore(for: $0)?.entries } ?? []
        let later = entries.firstIndex { $0.id == entry.entryId }.map { entries.count - $0 - 1 } ?? 0
        let count = later == 1 ? "1 message" : "\(later) messages"
        return entry.role == .user
            ? "Deletes this message and \(count) after it. Its text comes back to the composer."
            : "Deletes \(count) after this response."
    }

    private func rewind(_ chat: Chat, at context: TranscriptEntryContext) {
        guard let anchor = model.sessionStore(for: chat)?.entries.first(where: { $0.id == context.entryId })
        else { return }
        rewindingEntry = anchor.id
        controlError = nil
        Task { @MainActor in
            let outcome = await model.rewindSession(chat, anchor: anchor)
            rewindingEntry = nil
            switch outcome {
            case .rewound(let message):
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                show(notice: message)
            case .failed(let message):
                controlError = message
            }
        }
    }

    private func show(notice message: String) {
        notice = message
        noticeClear?.cancel()
        noticeClear = Task { @MainActor in
            try? await Task.sleep(for: .seconds(4))
            guard !Task.isCancelled else { return }
            notice = nil
        }
    }

    private func fork(_ chat: Chat, at context: TranscriptEntryContext) {
        guard let anchor = model.sessionStore(for: chat)?.entries.first(where: { $0.id == context.entryId })
        else { return }
        forkingEntry = anchor.id
        controlError = nil
        Task { @MainActor in
            let outcome = await model.forkSession(chat, anchor: anchor)
            forkingEntry = nil
            switch outcome {
            case .created(let forkId):
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                // Only follow it if the reader is still here (shell.rs).
                if path.last == ownRoute {
                    path = SessionNavigation.opening(forkId, in: path)
                }
            case .failed(let message):
                controlError = message
            }
        }
    }

    /// Back out of this session (it was archived or deleted from its menu).
    private func leave() {
        if let ix = path.lastIndex(of: ownRoute) {
            path = Array(path.prefix(ix))
        }
    }

    /// "space @ device" — short, like the home dropdown's rows. The space
    /// NAME (not the cwd basename: they differ for renamed spaces and
    /// worktree sessions), falling back to the cwd when the space row is gone.
    private var subtitle: String? {
        guard let location = locationSubtitle else { return nil }
        // A conversion under way or asked for says so first (§11).
        switch chat?.encryptionMark {
        case .converting: return "Encrypting… · \(location)"
        case .requested: return "Encryption requested · \(location)"
        default: return location
        }
    }

    /// Tablet canvas header subtitle: includes checkout branch alongside
    /// `project @ host` when present.
    private var tabletSessionSubtitle: String? {
        guard let base = subtitle else { return nil }
        guard let chat, !chat.isScratch, !chat.isHiddenFromSessions,
            let branch = chat.branch?.trimmingCharacters(in: .whitespacesAndNewlines), !branch.isEmpty
        else { return base }
        return "\(base) · \(branch)"
    }

    private var locationSubtitle: String? {
        guard let chat else { return nil }
        if chat.isScratch { return "Quick chat @ \(model.deviceName(chat.deviceId))" }
        // A workspace's own thread runs in its folder: name the workspace.
        if let owner = WorkspaceChatText.threadOwner(chat, in: model.data) {
            return "\(owner) · \(model.deviceName(chat.deviceId))"
        }
        let space =
            model.space(for: chat)?.displayName
            ?? chat.cwd.map { ($0 as NSString).lastPathComponent }
            ?? "?"
        return "\(space) @ \(model.deviceName(chat.deviceId))"
    }

    private func content(chat: Chat, store: SessionStore) -> some View {
        let status = liveStatus(chat: chat)
        let encryption = model.encryptionNotice(for: chat, store: store)
        let (activeScroll, transcriptMountId) = scrollCoordinator.activeTranscript(for: chat.id)
        let catalog = model.piCatalog(for: chat.deviceId)
        // The composer is a bottom SAFE-AREA BAR on the transcript, not a
        // VStack sibling: the scroll view then spans the full height down to
        // the keyboard, which is what lets UIKit's interactive
        // keyboard-dismiss (scrollDismissesKeyboard(.interactively) in
        // TranscriptView) track a downward drag — with a sibling composer the
        // scroll view ends above the keyboard and the pan never engages it.
        // `.id(transcriptMountId)` is scoped ONLY to `TranscriptView` inside a
        // stable `ZStack` container so `.safeAreaBar(edge: .bottom)` (which
        // hosts `ComposerView` and `ComposerUITextView`) keeps its identity
        // across same-workspace parallel topic switches without tearing down,
        // while the monotonic generation prevents a rapid `A -> B -> A` switch
        // from reviving a still-departing `TranscriptView(A)` with an unwired
        // `ScrollState`.
        return ZStack {
            TranscriptView(store: store, chatId: chat.id, scroll: activeScroll)
                .id(transcriptMountId)
                .transition(.identity)
        }
        .padding(.leading, duoOcclusionInsets.leading)
        .padding(.trailing, duoOcclusionInsets.trailing)
        .environment(\.transcriptTopicLead, topicLead(chat, store: store))
        .environment(\.transcriptRevealEntry, activeReveal(for: chat.id))
        // The registry row says this session HAS messages; an empty
        // transcript is therefore still hydrating (no disk snapshot yet,
        // checkpoint in flight) — show the pulse, not a black void. This
        // was "the session is blank when I open it" on a phone that had
        // never cached the doc.
        .overlay {
            // The fade is scoped to the overlay: on the transcript it also
            // animated the scroll view's jump to the arriving rows (see
            // TranscriptView's reveal).
            let emptyKind = WorkspaceEmptyCanvasKind.resolve(
                entries: store.entries,
                pendingSendsEmpty: store.pendingSends.isEmpty,
                lastMessageAt: chat.lastMessageAt,
                isLocked: encryption == .locked,
                botId: workspaceBot?.id,
                chatId: chat.id,
                segments: model.botRecords.segments)
            ZStack {
                switch emptyKind {
                case .hydrating:
                    TranscriptSkeleton()
                        .background(Theme.bg)
                case .workspaceStart:
                    if let bot = workspaceBot {
                        workspaceStart(bot, chat: chat, store: store)
                            .background(Theme.bg)
                    }
                case .newTopic:
                    if let bot = workspaceBot {
                        newTopicCanvas(bot, chat: chat, store: store)
                            .id(chat.id)
                    }
                case .none:
                    EmptyView()
                }
            }
            .motionAnimation(Motion.fadeQuick, value: emptyKind)
        }
        // The keyboard's own transition bounds the transcript's no-correct
        // window; didShow/didHide land the single measured glide (with timeout
        // fallback if a transition is cancelled or interrupted).
        .transcriptKeyboardTracking(
            activeScroll: { scrollCoordinator.active },
            setTransitioning: { scrollCoordinator.setKeyboardTransitioning($0) }
        )
        .safeAreaBar(edge: .top, spacing: 0) {
            if chat.isHiddenFromSessions, let data = model.data, let origin = ThreadOrigin.of(chat, in: data) {
                ThreadBanner(origin: origin, open: originAction(origin))
            }
        }
        .safeAreaBar(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    statusStrip(chat: chat, store: store, status: status, catalog: catalog)
                        // Only the progress bar's strip takes a tap (its card).
                        .allowsHitTesting(status == .working && sessionRow(chat: chat)?.progress != nil)
                        .lineLimit(1)
                    HStack(spacing: 8) {
                        if let bot = workspaceBot {
                            WorkspaceStatusAccessory(
                                bot: bot, needs: model.data?.needsYouCount(botId: bot.id) ?? 0,
                                hostOnline: model.data?.botHostOnline(bot) ?? false,
                                device: model.deviceName(bot.hostDeviceId),
                                openNeeds: { openBoard(.needsYou, botId: bot.id) },
                                resume: { setPaused(bot, false) })
                        }
                        SessionSubagentsAccessorySlot(
                            parent: chat, store: store, layoutMetrics: layoutMetrics
                        ) { childId in
                            path = SessionNavigation.opening(childId, in: path)
                        }
                    }
                    // Capsules here: the jump button rises clear of them.
                    .onGeometryChange(for: Bool.self) {
                        $0.size.width > 12
                    } action: { [scrollCoordinator] occupied in
                        scrollCoordinator.setStatusRowTrailing(occupied)
                    }
                    .padding(.trailing, 16)
                }
                .frame(minHeight: 44)
                if forkingEntry != nil || rewindingEntry != nil {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.mini)
                        Text(forkingEntry != nil ? "Forking…" : "Restarting…")
                            .font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                    }
                } else if let controlError {
                    Text(controlError).font(Theme.sans(12)).foregroundStyle(Theme.danger)
                        .padding(.horizontal, 20)
                } else if let notice {
                    Text(notice).font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                        .padding(.horizontal, 20)
                } else if let line = store.sentOutcomeLine {
                    // The host's word on the last answer or Stop sent
                    // from here (CommandOutcome).
                    Text(line).font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                        .padding(.horizontal, 20)
                        .accessibilityIdentifier("session-sent-outcome")
                } else if encryption == .unreadableRows {
                    EncryptionNoticeView(notice: .unreadableRows)
                }
                // On tablet/Duo tiers, WorkspaceSidebarBoard pins Shortcuts
                // at the foot of the left sidebar so the chat keeps full
                // vertical height. Compact mobile keeps the inline strip.
                if !shellTier.isTabletShell, let bot = workspaceBot, store.openInputRequest == nil,
                    case let shortcuts = model.data?.shortcuts(of: bot.id) ?? [], !shortcuts.isEmpty
                {
                    ShortcutBar(
                        shortcuts: shortcuts,
                        send: { sendRequest($0, chat: chat, store: store) },
                        reorder: { ids in
                            Task { try? await model.workspaceData().orderShortcuts(botId: bot.id, ids: ids) }
                        },
                        delete: { shortcut in
                            Task { try? await model.workspaceData().deleteShortcut(shortcutId: shortcut.id) }
                        }
                    )
                    .padding(.bottom, 8)
                }
                Group {
                    if chat.isReadOnlyThread {
                        // Only the workspace writes in its threads.
                        ThreadReadOnlyNote()
                    } else if let encryption, encryption.blocksSending {
                        // Nothing can be read or sent here yet.
                        EncryptionNoticeView(
                            notice: encryption,
                            unlock: model.config?.e2e?.status.recoverySet == true || model.demo != nil
                                ? { unlockingKeys = true } : nil)
                    } else if let request = store.openInputRequest, chat.isControllable {
                        QuestionPanel(
                            requestId: request.requestId, questions: request.questions,
                            maximumHeight: min(560, max(180, layoutMetrics.height * 0.72)),
                            canRespond: canControl(chat),
                            notice: store.inputAnswerFailure,
                            stop: {
                                guard canControl(chat) else { return }
                                controlError = store.sendInterrupt() ? nil : "Couldn't queue Stop. Please retry."
                            }
                        ) { requestId, answers in
                            guard canControl(chat) else { return }
                            controlError =
                                store.respondInput(requestId: requestId, answers: answers)
                                ? nil : "Couldn't queue your answer. Please retry."
                        }
                        .id(request.requestId)
                    } else {
                        // The `/` menu gets what's left above the composer
                        // and its status row (~175pt), so it never runs
                        // under the navigation bar with the keyboard up.
                        ComposerView(
                            store: store, chat: chat, runLive: runLive(chat: chat),
                            catalog: catalog, connectionRetry: connectionRetry,
                            slashMenuMaxHeight: min(
                                SlashMenuView.defaultMaxHeight,
                                max(160, layoutMetrics.height - 175)),
                            onSent: { scrollCoordinator.scrollToBottomAfterSend() })
                    }
                }
                .padding(.bottom, 8)
            }
            // The transcript's reading column, so a wide window (iPad)
            // keeps the composer under the messages.
            .frame(maxWidth: TranscriptView.maxContentWidth)
            .frame(maxWidth: .infinity)
            .padding(.leading, duoOcclusionInsets.leading)
            .padding(.trailing, duoOcclusionInsets.trailing)
            .padding(.bottom, duoOcclusionInsets.bottom)
            // Report the inset's global top edge — the visual line the
            // transcript's bottom pad should meet while pinned. Global
            // frames stay honest when the keyboard's inset math doesn't
            // (see TranscriptView.correctPin).
            .onGeometryChange(for: CGFloat.self) {
                $0.frame(in: .global).minY
            } action: { [scrollCoordinator] new in
                scrollCoordinator.updateInsetTop(new)
            }
            // safeAreaBar gives this custom control area the system's
            // scroll-edge treatment, like the navigation title above.
            // No additional material slab or tinted overlay.
        }
        .background(Theme.bg.ignoresSafeArea())
        .motionAnimation(Motion.fadeQuick, value: store.openInputRequest?.requestId)
    }

    private func liveStatus(chat: Chat) -> SessionStatus? {
        effectiveStatus(liveRow(chat: chat), now: nowMs())
    }

    /// Whether a run is live on the chat (Stop, Steer, the fork and restart
    /// gates): its row's run, not what waits on the owner. A blocked goal
    /// after its run ended reads awaiting input in `liveStatus` but runs
    /// nothing (docs/design/commands.md §18.1).
    private func runLive(chat: Chat) -> Bool {
        sessionRunLive(liveRow(chat: chat), now: nowMs())
    }

    private func liveRow(chat: Chat) -> SessionRow? {
        if let demo = model.demo { return demo.sessions[chat.id] }
        return model.workspace?.sessions[chat.id]
    }

    /// `Chat.isControllable` (Pi or a native Claude chat) on a reachable host.
    private func canControl(_ chat: Chat) -> Bool {
        chat.isControllable
            && (model.demo != nil || (model.connected && model.deviceOnline(chat.deviceId)))
    }

    /// Reserved 24pt status strip (shell.rs render_status_strip) — Working
    /// shows the sunrise spinner + rotating flavour word + elapsed; a context
    /// recovery under way (render.rs `render_recovery_trailer`) shows the
    /// spinner + what it is doing; Errored shows "Run failed"; the strip
    /// always reserves its height so the composer never shifts. A long turn's
    /// narrated progress (render.rs's trailer bar) fills the rest of the row
    /// with its bar and percentage; a tap opens its stages. An extension's
    /// latest notice (a rate-limit warning, compact) shows in faint ink for
    /// 90 s where the strip is otherwise quiet, dismissable, and after the
    /// elapsed time while a turn works without a bar.
    private func statusStrip(
        chat: Chat, store: SessionStore, status: SessionStatus?, catalog: RemotePiCatalog
    ) -> some View {
        let transportReady =
            model.demo != nil || (model.connected && model.deviceOnline(chat.deviceId) && store.connected)
        let connection = SessionConnectionPhase.resolve(
            transportReady: transportReady,
            // A read-only thread has no composer to pick a model in.
            needsCatalog: chat.isControllable && store.openInputRequest == nil && !chat.isReadOnlyThread,
            catalogMatches: catalog.deviceId == chat.deviceId,
            catalogLoading: catalog.loading,
            catalogError: catalog.error,
            modelAvailable: HarnessCatalog.chatModelAvailable(
                catalog.models(for: chat.deviceId), model: chat.config?.model, harness: chat.config?.harness ?? ""))
        let row = sessionRow(chat: chat)
        let needsTick = status == .working || row?.recovery != nil || row?.notice != nil
        return Group {
            if needsTick {
                TimelineView(.periodic(from: .now, by: 1)) { _ in
                    statusStripContent(
                        chat: chat, connection: connection, status: status, catalogReason: catalog.reason, now: nowMs())
                }
            } else {
                statusStripContent(
                    chat: chat, connection: connection, status: status, catalogReason: catalog.reason, now: nowMs())
            }
        }
    }

    private func statusStripContent(
        chat: Chat, connection: SessionConnectionPhase, status: SessionStatus?, catalogReason: String?, now: Int64
    ) -> some View {
        // The working strip wins, as the desktop's working trailer does;
        // a recovery an engine left behind stops showing once stale.
        let recovery =
            status == .working
            ? nil : sessionRow(chat: chat)?.recovery.flatMap { $0.isLive(now: now) ? $0 : nil }
        let progress =
            connection == .ready && recovery == nil && status == .working ? sessionRow(chat: chat)?.progress : nil
        // An extension's latest notice (a rate-limit warning): a quiet
        // line where the strip is otherwise quiet, after the elapsed
        // time while a turn works without a progress bar.
        let notice =
            connection == .ready && recovery == nil && status != .errored && progress == nil
            ? shownNotice(chat: chat, now: now) : nil
        // Every state but a quiet, connected session draws something here.
        let showing =
            connection != .ready || status == .working || status == .errored || recovery != nil
            || notice != nil
        return HStack(spacing: 6) {
            if connection != .ready {
                SessionConnectionIndicator(
                    phase: connection, reason: catalogReason, retryRevision: connectionRetry
                ) {
                    connectionRetry += 1
                    model.foregrounded()
                }
            } else if let recovery {
                let text = recovery.trailerText(now: now)
                WorkingSpinner()
                Text("\(text.word)…")
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textMuted)
                    .layoutPriority(1)
                Text(text.tail)
                    .font(Theme.sans(11))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .truncationMode(.tail)
            } else {
                switch status {
                case .working:
                    WorkingSpinner()
                    let startedAt = sessionStartedAt(chat: chat)
                    let elapsed = (now - startedAt) / 1000
                    Text("\(Motion.flavourWord(seed: Motion.flavourSeed(chat.id), elapsedSecs: elapsed))…")
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.textMuted)
                        .layoutPriority(1)
                    Text(Motion.formatElapsed(elapsed))
                        .font(Theme.sans(11))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                        .fixedSize()
                    if let notice {
                        Text(notice.displayText)
                            .font(Theme.sans(11))
                            .foregroundStyle(Theme.textFaint)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .accessibilityIdentifier("session-notice")
                    }
                    if let progress {
                        RunProgressBar(progress: progress)
                            .frame(minWidth: 40, maxWidth: .infinity)
                            .padding(.leading, 2)
                        Text("\(progress.shownPercent)%")
                            .font(Theme.sans(11))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .fixedSize()
                            .accessibilityHidden(true)  // the bar's value reads it
                    }
                case .errored:
                    // An Antigravity turn that couldn't start says why
                    // and where to fix it (the host's warning notice).
                    let agyError = sessionRow(chat: chat)?.notice
                        .flatMap { $0.isLive(now: now) ? NoticeText.antigravityTurnError($0.text) : nil }
                    Text(agyError ?? "Run failed")
                        .font(Theme.sans(11))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(2)
                        .accessibilityIdentifier("session-run-failed")
                default:
                    if let notice {
                        Text(notice.displayText)
                            .font(Theme.sans(11))
                            .foregroundStyle(Theme.textFaint)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .accessibilityIdentifier("session-notice")
                        Button {
                            dismissedNotice = (chat.id, notice.at)
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 9, weight: .semibold))
                                .foregroundStyle(Theme.textFaint)
                                .frame(width: 22, height: 22)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Dismiss")
                        .accessibilityIdentifier("session-notice-dismiss")
                    } else {
                        EmptyView()
                    }
                }
            }
        }
        .modifier(StatusCapsule(active: showing))
        .contentShape(Capsule())
        .onTapGesture { if progress != nil { showingProgress = true } }
        .accessibilityElement(children: progress != nil ? .combine : .contain)
        .accessibilityAddTraits(progress != nil ? .isButton : [])
        .accessibilityHint(progress != nil ? "Shows the turn's steps" : "")
        .accessibilityIdentifier(progress != nil ? "run-progress" : "")
        .popover(
            isPresented: Binding(
                get: { showingProgress && progress != nil }, set: { showingProgress = $0 })
        ) {
            if let progress { RunProgressCard(progress: progress) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.leading, 16)  // the capsule on the composer's edge, its text on the composer's
    }

    /// The chat's extension notice the strip shows at `now`: live and not
    /// dismissed here (a newer one shows again).
    private func shownNotice(chat: Chat, now: Int64) -> SessionNotice? {
        guard let notice = sessionRow(chat: chat)?.notice, notice.isLive(now: now) else { return nil }
        if let dismissed = dismissedNotice, dismissed.chat == chat.id, dismissed.at == notice.at { return nil }
        return notice
    }

    private func sessionRow(chat: Chat) -> SessionRow? {
        model.demo?.sessions[chat.id] ?? model.workspace?.sessions[chat.id]
    }

    private func sessionStartedAt(chat: Chat) -> Int64 {
        let row = sessionRow(chat: chat)
        return row?.startedAt ?? row?.updatedAt ?? nowMs()
    }
}

/// A status item over the transcript (the run status, the subagents count):
/// its own pure Liquid Glass capsule via `floatingGlassSurface` so the status
/// row, shortcut chips, jump button, and composer share one glass family.
/// Inactive draws nothing.
struct StatusCapsule: ViewModifier {
    var active = true
    /// A button's capsule: the glass itself answers the press.
    var interactive = false

    func body(content: Content) -> some View {
        if active {
            content
                .padding(.horizontal, 10)
                .frame(height: 28)
                .floatingGlassSurface(in: Capsule(), interactive: interactive)
        } else {
            content
                .frame(height: 28)
        }
    }
}

/// Isolated Duo Vertical Bar workspace action buttons so toggling left/right
/// panels or changing `needs` counts only updates these buttons instead of
/// re-evaluating `SessionView.body` or recreating the rail's `AnyView`.
private struct DuoWorkspaceVerticalRailActionsView<MenuContent: View>: View {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let shell: TabletShellController
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        let needs = model.data?.needsYouCount(botId: bot.id) ?? 0
        let isOpen = shell.isRightPanelOpen
        let target = shell.rightDetailTarget
        let historyActive = isOpen && target == .history(botId: bot.id)
        let detailOpenForBot = isOpen && target?.botId == bot.id

        DuoVerticalRailIconButton(
            symbol: "sidebar.trailing",
            label: detailOpenForBot ? "Hide Details" : "Show Details",
            value: needs > 0 ? WorkspaceChatText.needsYou(needs) : "",
            active: detailOpenForBot,
            badgeCount: !detailOpenForBot ? needs : 0,
            identifier: "workspace-board",
            shortcut: KeyboardShortcut("i", modifiers: [.command, .option])
        ) {
            if detailOpenForBot {
                shell.closeRightDetail()
            } else {
                shell.openRightDetail(shell.reopenTarget(for: bot.id, needsCount: needs))
            }
        }
        DuoVerticalRailIconButton(
            symbol: "magnifyingglass",
            label: "Search History",
            active: historyActive,
            identifier: "workspace-history",
            shortcut: KeyboardShortcut("f", modifiers: [.command, .shift])
        ) {
            shell.toggleRightDetail(.history(botId: bot.id))
        }
        DuoVerticalRailMenuButton(label: "Workspace menu", identifier: "workspace-menu") {
            menuContent
        }
    }
}

/// Isolated iPad frameless workspace floating controls so toggling sidebar or
/// right detail panels never invalidates `SessionView.body`.
private struct FramelessWorkspaceControlsView<MenuContent: View>: View {
    let bot: Bot
    let shell: TabletShellController
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        GlassEffectContainer(spacing: 8) {
            HStack(spacing: 8) {
                CanvasHeaderSidebarSlot(shell: shell)
                Spacer(minLength: 0)
                HStack(spacing: 2) {
                    TabletWorkspaceHeaderTrailingView(bot: bot, shell: shell) {
                        menuContent
                    }
                }
                .padding(.horizontal, 4)
                .padding(.vertical, 2)
                .glassEffect(.regular.interactive(), in: Capsule())
                .fixedSize(horizontal: true, vertical: false)
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tablet-workspace-controls")
    }
}

/// Isolated trailing workspace header controls so observing `shell.isRightPanelOpen`
/// and `shell.rightDetailTarget` stays out of `SessionView.body`.
private struct TabletWorkspaceHeaderTrailingView<MenuContent: View>: View {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let shell: TabletShellController
    @ViewBuilder var menuContent: MenuContent

    var body: some View {
        let needs = model.data?.needsYouCount(botId: bot.id) ?? 0
        let isOpen = shell.isRightPanelOpen
        let target = shell.rightDetailTarget
        let historyActive = isOpen && target == .history(botId: bot.id)
        let detailOpenForBot = isOpen && target?.botId == bot.id

        CanvasHeaderIconButton(
            symbol: "magnifyingglass",
            label: "Search History",
            active: historyActive,
            identifier: "workspace-history",
            shortcut: KeyboardShortcut("f", modifiers: [.command, .shift])
        ) {
            shell.toggleRightDetail(.history(botId: bot.id))
        }
        CanvasHeaderIconButton(
            symbol: "sidebar.trailing",
            label: detailOpenForBot ? "Hide Details" : "Show Details",
            value: needs > 0 ? WorkspaceChatText.needsYou(needs) : "",
            active: detailOpenForBot,
            showAttentionDot: !detailOpenForBot && needs > 0,
            identifier: "workspace-board",
            shortcut: KeyboardShortcut("i", modifiers: [.command, .option])
        ) {
            if detailOpenForBot {
                shell.closeRightDetail()
            } else {
                shell.openRightDetail(shell.reopenTarget(for: bot.id, needsCount: needs))
            }
        }
        CanvasHeaderMenuButton(label: "Workspace menu", identifier: "workspace-menu") {
            menuContent
        }
    }
}
