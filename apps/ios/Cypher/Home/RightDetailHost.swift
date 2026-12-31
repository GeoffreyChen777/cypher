// Unified details-only Right Panel Host for tablet and iPhone Duo tiers
// (`.threeColumn`, `.twoColumn`, `.portraitOverlay`).
//
// Hosts every Workspace detail item (`RightDetailTarget`: board detail pages,
// inline `HistorySearchView`, live workspace-started sessions, read-only hidden
// threads) as well as the active session's `SessionInspector` (Files / Changes /
// Side Chat) when no workspace detail target is open. Keeps an isolated
// navigation stack ONLY for genuine sub-drills, keyed by `.id(target)` so
// picking another sidebar item replaces the panel directly.

import SwiftUI

extension TabletChatOpenAction {
    /// Classifies a `Chat` row into its deterministic tablet destination.
    static func resolve(
        chat: Chat?,
        chatId: String,
        activeBotId: String?,
        activeBotChatId: String? = nil,
        startedByWorkBotId: String? = nil
    ) -> TabletChatOpenAction {
        resolve(
            chatId: chatId,
            isWorkspaceChat: chat?.isWorkspaceChat == true,
            isReadOnlyThread: chat?.isReadOnlyThread == true,
            botId: chat?.bot?.botId,
            workspaceSessionBotId: chat?.workspaceSessionOf ?? startedByWorkBotId,
            activeBotId: activeBotId,
            activeBotChatId: activeBotChatId)
    }
}

/// Unified Right Detail Panel host mounted inside `TabletShellView`'s right zone.
/// Receives its active `target` and `inspectorContent` snapshots from
/// `TabletShellView` so closing the right panel keeps its content intact while
/// sliding offscreen (instead of flashing blank on frame 0).
struct RightDetailHost: View {
    @Environment(AppModel.self) private var model
    let shell: TabletShellController
    let target: RightDetailTarget?
    let inspectorContent: AnyView?
    /// Keeps one empty `BotBoard` `NavigationStack` mounted offscreen once
    /// launch settles so the very first right-panel open never pays the
    /// `UINavigationController` creation stall on frame 0.
    var warmShell = false
    let onOpenRoute: (Route) -> Void

    private var activeBotPage: (botId: String, page: BotPage)? {
        guard case .botPage(let botId, let page) = target else { return nil }
        return (botId, normalizedPage(page, botId: botId))
    }

    var body: some View {
        let botPage = activeBotPage
        let mountWarmBoard = warmShell || botPage != nil
        ZStack {
            if mountWarmBoard {
                BotBoard(
                    warmBotId: botPage?.botId,
                    initial: botPage?.page,
                    openChat: { chatId in
                        if let botId = botPage?.botId {
                            openChat(chatId, activeBotId: botId)
                        }
                    },
                    close: closeRightDetail
                )
                .environment(
                    \.openBotChat,
                    { chatId in
                        if let botId = botPage?.botId {
                            openChat(chatId, activeBotId: botId)
                        }
                    }
                )
                .environment(
                    \.openBotPage,
                    { nextPage in
                        if let botId = botPage?.botId {
                            openPage(nextPage, botId: botId)
                        }
                    }
                )
                .environment(
                    \.openBotRoute,
                    { route in
                        closeRightDetail()
                        onOpenRoute(route)
                    }
                )
                .environment(
                    \.seedComposer,
                    { text in
                        if let botId = botPage?.botId, let bot = model.bot(id: botId) {
                            model.offerDraft(text, chatId: model.focusedTopicChatId(for: bot))
                        }
                    }
                )
                .opacity(botPage == nil ? 0 : 1)
                .allowsHitTesting(botPage != nil)
                .accessibilityHidden(botPage == nil)
            }
            if let target, botPage == nil {
                transientTargetContent(for: target)
            } else if target == nil, let inspectorContent {
                inspectorContent
            }
        }
    }

    @ViewBuilder
    private func transientTargetContent(for target: RightDetailTarget) -> some View {
        switch target {
        case .botPage:
            EmptyView()

        case .history(let botId):
            if let bot = model.bot(id: botId) {
                HistorySearchView(
                    bot: bot,
                    onClose: closeRightDetail,
                    onOpenWork: { workId in
                        shell.openRightDetail(.botPage(botId: bot.id, page: .workItem(workId)))
                    }
                ) { jump in
                    handleHistoryJump(jump, bot: bot)
                }
                .id(target.id)
            } else {
                VStack(spacing: 0) {
                    RightPanelHeader(
                        title: "History",
                        symbol: "magnifyingglass",
                        closeIdentifier: "right-panel-close",
                        onClose: closeRightDetail)
                    ContentUnavailableView(
                        "No Workspace", systemImage: "questionmark.square.dashed",
                        description: Text("It may have been deleted on another device.")
                    )
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .id(target.id)
            }

        case .session(let chatId, let botId):
            RightPanelSessionHost(
                chatId: chatId,
                readOnlyThread: false,
                onOpenChat: { nextId in openChat(nextId, activeBotId: botId) },
                onOpenRoute: { route in
                    closeRightDetail()
                    onOpenRoute(route)
                },
                close: closeRightDetail
            )
            .id(target.id)

        case .thread(let chatId, let botId):
            RightPanelSessionHost(
                chatId: chatId,
                readOnlyThread: true,
                onOpenChat: { nextId in openChat(nextId, activeBotId: botId) },
                onOpenRoute: { route in
                    closeRightDetail()
                    onOpenRoute(route)
                },
                close: closeRightDetail
            )
            .id(target.id)

        case .artifact(let page):
            ArtifactViewer(
                page: page,
                shelf: shell.rightArtifactShelf,
                hostedInRightPanel: true,
                initialState: shell.rightArtifactState,
                onClose: closeRightDetail,
                onExpandFullscreen: { currentPage, state in
                    shell.expandArtifactToFullscreen(page: currentPage, state: state)
                },
                onStateChange: { state in
                    shell.updateRightArtifactState(state)
                }
            )
            .id(target.id)
        }
    }

    /// Never shows `BotOverviewPage` in the tablet Right Detail Panel; maps it
    /// to `.needsYou` when items need attention else `.activity`.
    private func normalizedPage(_ page: BotPage, botId: String) -> BotPage {
        guard page == .overview else { return page }
        let needs = model.data?.needsYouCount(botId: botId) ?? 0
        return needs > 0 ? .needsYou : .activity
    }

    private func openPage(_ page: BotPage, botId: String) {
        let effectivePage = normalizedPage(page, botId: botId)
        shell.openRightDetail(.botPage(botId: botId, page: effectivePage))
    }

    private func handleHistoryJump(_ jump: TopicJump, bot: Bot) {
        if jump.current {
            if model.focusedTopicChatId(for: bot) != jump.chatId {
                model.selectWorkspaceTopic(botId: bot.id, chatId: jump.chatId)
            }
            if !jump.entryId.isEmpty {
                shell.revealTranscriptEntry(jump.entryId, in: jump.chatId)
            }
            if shell.isRightPanelDrawer {
                closeRightDetail()
            }
        } else {
            let entryId = jump.entryId.isEmpty ? nil : jump.entryId
            shell.openRightDetail(.botPage(botId: bot.id, page: .topic(jump.segmentId, entryId: entryId)))
        }
    }

    private func openChat(_ chatId: String, activeBotId: String) {
        let chat = model.chat(id: chatId)
        let activeBot = model.bot(id: activeBotId)
        let activeFocusedChatId = activeBot.map { model.focusedTopicChatId(for: $0) }
        let isOpenTopicOfActiveBot =
            model.data?.allOpenTopics(of: activeBotId).contains(where: { $0.chatId == chatId }) == true
        let action = TabletChatOpenAction.resolve(
            chat: chat,
            chatId: chatId,
            activeBotId: activeBotId,
            activeBotChatId: isOpenTopicOfActiveBot ? chatId : activeFocusedChatId,
            startedByWorkBotId: model.data?.startedBy(chatId: chatId)?.work.botId)
        switch action {
        case .focusCurrentWorkspaceChat:
            if isOpenTopicOfActiveBot || chat?.bot?.botId == activeBotId {
                model.selectWorkspaceTopic(botId: activeBotId, chatId: chatId)
            }
            closeRightDetail()
        case .openWorkspaceInCanvas(let botId):
            closeRightDetail()
            onOpenRoute(.bot(botId))
        case .openInRightPanel(let target):
            shell.openRightDetail(target)
        case .openSessionInCanvas(let id):
            closeRightDetail()
            onOpenRoute(.chat(id))
        }
    }

    private func closeRightDetail() {
        shell.closeRightDetail()
    }
}

/// Hosts a live workspace-started session (or read-only hidden workspace thread)
/// inside the tablet shell's Right Detail Panel with its own isolated
/// `NavigationStack`, isolated shell environment (keeping compact native
/// navigation bar), and an explicit Close button (`right-panel-close`).
struct RightPanelSessionHost: View {
    @Environment(AppModel.self) private var model
    let chatId: String
    var readOnlyThread = false
    var onOpenChat: ((String) -> Void)? = nil
    var onOpenRoute: ((Route) -> Void)? = nil
    let close: () -> Void

    @State private var sessionPath: [Route]

    init(
        chatId: String,
        readOnlyThread: Bool = false,
        onOpenChat: ((String) -> Void)? = nil,
        onOpenRoute: ((Route) -> Void)? = nil,
        close: @escaping () -> Void
    ) {
        self.chatId = chatId
        self.readOnlyThread = readOnlyThread
        self.onOpenChat = onOpenChat
        self.onOpenRoute = onOpenRoute
        self.close = close
        _sessionPath = State(initialValue: [.chat(chatId)])
    }

    var body: some View {
        let isReadOnly = readOnlyThread || model.chat(id: chatId)?.isReadOnlyThread == true
        NavigationStack(path: pushed) {
            Group {
                if isReadOnly {
                    BotThreadPage(chatId: chatId)
                        .environment(\.openBotChat, onOpenChat)
                        .environment(\.openBotRoute, onOpenRoute)
                } else {
                    SessionView(chatId: chatId, path: $sessionPath)
                        .id(chatId)
                }
            }
            .navigationDestination(for: Route.self) { route in
                RouteDestination(route: route, path: $sessionPath)
            }
        }
        // Keep the nested right-panel session isolated from the main tablet
        // shell's canvas header and inspector slot while giving it the unified
        // 48pt RightPanelHeader close control.
        .environment(\.tabletShell, nil)
        .environment(\.adaptiveShellTier, .compactStack)
        .environment(\.detailInspector, nil)
        .environment(\.openArtifact, nil)
        .environment(\.rightPanelClose, RightPanelCloseAction(perform: close))
        .environment(\.rightPanelIsSubpage, false)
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
