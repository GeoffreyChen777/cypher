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
struct RightDetailHost: View {
    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let shell: TabletShellController
    let inspector: DetailInspector
    let onOpenRoute: (Route) -> Void

    var body: some View {
        if let target = shell.rightDetailTarget {
            targetContent(for: target)
        } else if let content = inspector.content {
            content
        }
    }

    @ViewBuilder
    private func targetContent(for target: RightDetailTarget) -> some View {
        switch target {
        case .botPage(let botId, let page):
            let effectivePage = normalizedPage(page, botId: botId)
            BotBoard(
                botId: botId,
                initial: effectivePage,
                openChat: { chatId in
                    openChat(chatId, activeBotId: botId)
                },
                close: closeRightDetail
            )
            .id(target.id)
            .background(Theme.surface.ignoresSafeArea())
            .environment(\.openBotChat, { chatId in openChat(chatId, activeBotId: botId) })
            .environment(\.openBotPage, { nextPage in openPage(nextPage, botId: botId) })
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
                    if let bot = model.bot(id: botId) {
                        model.offerDraft(text, chatId: bot.chatId)
                    }
                })

        case .history(let botId):
            if let bot = model.bot(id: botId) {
                HistorySearchView(bot: bot, onClose: closeRightDetail) { jump in
                    handleHistoryJump(jump, bot: bot)
                }
                .id(target.id)
            } else {
                NavigationStack {
                    ContentUnavailableView(
                        "No Workspace", systemImage: "questionmark.square.dashed",
                        description: Text("It may have been deleted on another device.")
                    )
                    .background(Theme.surface.ignoresSafeArea())
                    .navigationTitle("History")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .topBarTrailing) {
                            Button("Close", systemImage: "xmark", action: closeRightDetail)
                                .accessibilityIdentifier("right-panel-close")
                        }
                    }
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
        withAnimation(reduceMotion ? nil : Motion.resize) {
            shell.openRightDetail(.botPage(botId: botId, page: effectivePage))
        }
    }

    private func handleHistoryJump(_ jump: TopicJump, bot: Bot) {
        if jump.current {
            shell.revealTranscriptEntry(jump.entryId, in: bot.chatId)
            if shell.isRightPanelDrawer {
                closeRightDetail()
            }
        } else {
            let entryId = jump.entryId.isEmpty ? nil : jump.entryId
            withAnimation(reduceMotion ? nil : Motion.resize) {
                shell.openRightDetail(.botPage(botId: bot.id, page: .topic(jump.segmentId, entryId: entryId)))
            }
        }
    }

    private func openChat(_ chatId: String, activeBotId: String) {
        let chat = model.chat(id: chatId)
        let action = TabletChatOpenAction.resolve(
            chat: chat,
            chatId: chatId,
            activeBotId: activeBotId,
            activeBotChatId: model.bot(id: activeBotId)?.chatId,
            startedByWorkBotId: model.data?.startedBy(chatId: chatId)?.work.botId)
        switch action {
        case .focusCurrentWorkspaceChat:
            closeRightDetail()
        case .openWorkspaceInCanvas(let botId):
            closeRightDetail()
            onOpenRoute(.bot(botId))
        case .openInRightPanel(let target):
            withAnimation(reduceMotion ? nil : Motion.resize) {
                shell.openRightDetail(target)
            }
        case .openSessionInCanvas(let id):
            closeRightDetail()
            onOpenRoute(.chat(id))
        }
    }

    private func closeRightDetail() {
        withAnimation(reduceMotion ? nil : Motion.resize) {
            shell.closeRightDetail()
        }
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
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Close", systemImage: "xmark", action: close)
                        .accessibilityIdentifier("right-panel-close")
                }
                .duoAxisBehavior(.verticalPreferred)
            }
            .navigationDestination(for: Route.self) { route in
                RouteDestination(route: route, path: $sessionPath)
            }
        }
        // Keep the nested right-panel session fully isolated from the main
        // tablet shell: no TabletCanvasHeader, no sidebar toggle, and no shared
        // inspector slot.
        .environment(\.tabletShell, nil)
        .environment(\.adaptiveShellTier, .compactStack)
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
