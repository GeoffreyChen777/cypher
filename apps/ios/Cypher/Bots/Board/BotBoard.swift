// A workspace's board: its own NavigationStack, presented over the
// workspace chat (a sheet on iPhone, an inspector column on iPad), whose
// root is the page it opened on and which pushes `BotPage`s. `BotPageView`
// maps each page to its screen; every page group lives in a file of its own
// (Board/, Connections/, Memory/), so this file only changes when a page is
// added. Pages open sessions through `\.openBotChat` (the presenter leaves
// the board and shows the chat); a hidden thread the board names opens
// read-only inside it (`BotThreadLink`).

import SwiftUI

extension EnvironmentValues {
    /// `openBotChat`, doing nothing where nothing can be opened.
    var botOpenChat: (String) -> Void { openBotChat ?? { _ in } }
}

/// A hidden thread (an orchestration's, a routine's, a connection's) pushed
/// onto the board, read-only.
struct BotThreadLink: Hashable {
    let chatId: String
}

struct BotBoard: View {
    let botId: String?
    var initial: BotPage?
    var openChat: (String) -> Void = { _ in }
    /// The toolbar's ×; nil dismisses (a sheet).
    var close: (() -> Void)?

    @Environment(\.dismiss) private var dismiss
    @Environment(\.boardPageShown) private var pageShown
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @State private var path = NavigationPath()

    private struct RootKey: Hashable {
        let botId: String?
        let page: BotPage?
    }

    init(
        botId: String, initial: BotPage = .overview, openChat: @escaping (String) -> Void = { _ in },
        close: (() -> Void)? = nil
    ) {
        self.botId = botId
        self.initial = initial
        self.openChat = openChat
        self.close = close
    }

    /// Persistent warm tablet-shell host (`botId == nil` mounts an empty
    /// `NavigationStack` offscreen so the first board open avoids cold
    /// `UINavigationController` creation).
    init(
        warmBotId: String?, initial: BotPage?, openChat: @escaping (String) -> Void = { _ in },
        close: (() -> Void)? = nil
    ) {
        self.botId = warmBotId
        self.initial = initial
        self.openChat = openChat
        self.close = close
    }

    /// The stub presenter's call.
    init(botId: String, page: BotPage) {
        self.init(botId: botId, initial: page)
    }

    var body: some View {
        let close = close ?? { dismiss() }
        let rootKey = RootKey(botId: botId, page: initial)
        NavigationStack(path: $path) {
            Group {
                if let botId, let initial {
                    BotPageView(botId: botId, page: initial)
                        .id(rootKey)
                        .environment(\.rightPanelIsSubpage, false)
                } else {
                    Color.clear
                        .containerBackground(.clear, for: .navigation)
                        .toolbar(.hidden, for: .navigationBar)
                }
            }
            .toolbar {
                if !hostedInGlassPanel {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Close", systemImage: "xmark", action: close)
                            .accessibilityIdentifier("board-close")
                    }
                }
            }
            .navigationDestination(for: BotPage.self) { page in
                // The phone's sheet grows for a page that needs the room.
                if let botId {
                    BotPageView(botId: botId, page: page)
                        .environment(\.rightPanelIsSubpage, true)
                        .onAppear { pageShown?(page) }
                }
            }
            .navigationDestination(for: BotThreadLink.self) {
                BotThreadPage(chatId: $0.chatId)
                    .environment(\.rightPanelIsSubpage, true)
            }
        }
        .onChange(of: rootKey) { _, _ in
            if !path.isEmpty {
                path = NavigationPath()
            }
        }
        .environment(\.openBotChat, openChat)
        .environment(\.rightPanelClose, hostedInGlassPanel ? RightPanelCloseAction(perform: close) : nil)
    }
}

/// The screen for one board page.
struct BotPageView: View {
    let botId: String
    let page: BotPage

    var body: some View {
        switch page {
        case .overview: BotOverviewPage(botId: botId)
        case .needsYou: NeedsYouPage(botId: botId)
        case .approval(let id): ApprovalPage(botId: botId, approvalId: id)
        case .asking(let chatId, let workId): AskingPage(botId: botId, chatId: chatId, workId: workId)
        case .work: WorkListPage(botId: botId)
        case .workItem(let id): WorkItemPage(botId: botId, workId: id)
        case .routines: RoutineListPage(botId: botId)
        case .routine(let id): RoutinePage(botId: botId, routineId: id)
        case .routineForm(let id): RoutineFormPage(botId: botId, routineId: id)
        case .projects: BotProjectListPage(botId: botId)
        case .project(let id): BotProjectPage(botId: botId, spaceId: id)
        case .activity: BotActivityPage(botId: botId)
        case .connections: ConnectionListPage(botId: botId)
        case .connection(let id): ConnectionPage(botId: botId, connectionId: id)
        case .exchange(let id): ExchangePage(botId: botId, exchangeId: id)
        case .connect: ConnectPage(botId: botId)
        case .memory(let scope): MemoryPage(botId: botId, scope: scope)
        case .memoryFile(let scope, let path): MemoryFilePage(botId: botId, scope: scope, path: path)
        case .post(let entryId): BotPostPage(botId: botId, entryId: entryId)
        case .decisions(let segmentId): DecisionsPage(botId: botId, segmentId: segmentId)
        case .topic(let segmentId, let entryId):
            TopicConversationPage(botId: botId, segmentId: segmentId, entryId: entryId)
        case .history:
            BotHistoryBoardPage(botId: botId)
        }
    }
}

/// Hosts `HistorySearchView` inside the phone board sheet's `NavigationStack`
/// (pushing archived topics and executed work items cleanly).
private struct BotHistoryBoardPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openBotChat) private var openChat
    @Environment(\.dismiss) private var dismiss
    let botId: String
    @State private var pushedPage: BotPage?

    var body: some View {
        if let bot = model.bot(id: botId) {
            HistorySearchView(
                bot: bot,
                embeddedInNavigation: true,
                onOpenWork: { workId in
                    pushedPage = .workItem(workId)
                }
            ) { jump in
                if jump.current {
                    openChat?(jump.chatId)
                    dismiss()
                } else {
                    let entry = jump.entryId.isEmpty ? nil : jump.entryId
                    pushedPage = .topic(jump.segmentId, entryId: entry)
                }
            }
            .navigationDestination(item: $pushedPage) { page in
                BotPageView(botId: botId, page: page)
                    .environment(\.rightPanelIsSubpage, true)
            }
        } else {
            ContentUnavailableView(
                "No Workspace", systemImage: "questionmark.square.dashed",
                description: Text("It may have been deleted on another device."))
        }
    }
}

/// A board page's list: inset-grouped on the phone sheet, or a single-layer
/// transparent list under `RightPanelHeader` inside the tablet/Duo glass card.
struct BotPageList<Content: View, Actions: View>: View {
    let title: String
    var symbol: String? = nil
    var tint: Color = Theme.textMuted
    @ViewBuilder var panelActions: Actions
    @ViewBuilder var content: Content

    var body: some View {
        List {
            content
        }
        .botPageStyle(title: title, symbol: symbol, tint: tint) {
            panelActions
        }
    }
}

extension BotPageList where Actions == EmptyView {
    init(
        title: String,
        symbol: String? = nil,
        tint: Color = Theme.textMuted,
        @ViewBuilder content: () -> Content
    ) {
        self.init(
            title: title,
            symbol: symbol,
            tint: tint,
            panelActions: { EmptyView() },
            content: content)
    }
}

extension View {
    /// Every board page's list: inset-grouped on the app's surface on compact
    /// phone sheets, and a clean single-layer transparent list under the
    /// unified 48pt `RightPanelHeader` inside the tablet/Duo Liquid Glass card.
    func botPageStyle(title: String, symbol: String? = nil, tint: Color = Theme.textMuted) -> some View {
        modifier(
            BotPageStyleModifier(
                title: title, symbol: symbol, tint: tint, topAccessory: { EmptyView() }, panelActions: { EmptyView() }))
    }

    func botPageStyle<Actions: View>(
        title: String,
        symbol: String? = nil,
        tint: Color = Theme.textMuted,
        @ViewBuilder panelActions: () -> Actions
    ) -> some View {
        modifier(
            BotPageStyleModifier(
                title: title, symbol: symbol, tint: tint, topAccessory: { EmptyView() }, panelActions: panelActions))
    }

    func botPageStyleWithTopAccessory<TopAccessory: View>(
        title: String,
        symbol: String? = nil,
        tint: Color = Theme.textMuted,
        @ViewBuilder topAccessory: () -> TopAccessory
    ) -> some View {
        modifier(
            BotPageStyleModifier(
                title: title, symbol: symbol, tint: tint, topAccessory: topAccessory, panelActions: { EmptyView() }))
    }
}

private struct BotPageStyleModifier<TopAccessory: View, Actions: View>: ViewModifier {
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelClose) private var rightPanelClose
    @Environment(\.rightPanelIsSubpage) private var isSubpage
    @Environment(\.dismiss) private var dismiss
    let title: String
    let symbol: String?
    let tint: Color
    @ViewBuilder var topAccessory: TopAccessory
    @ViewBuilder var panelActions: Actions

    func body(content: Content) -> some View {
        if hostedInGlassPanel {
            VStack(spacing: 0) {
                RightPanelHeader(
                    title: title,
                    symbol: symbol,
                    tint: tint,
                    showBack: isSubpage,
                    onBack: isSubpage ? { dismiss() } : nil,
                    closeIdentifier: "board-close",
                    onClose: rightPanelClose.map { action in { action() } }
                ) {
                    panelActions
                }
                if TopAccessory.self != EmptyView.self {
                    topAccessory
                }
                content
                    .listStyle(.grouped)
                    .listSectionSpacing(6)
                    .contentMargins(.top, 2, for: .scrollContent)
                    .scrollContentBackground(.hidden)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .containerBackground(.clear, for: .navigation)
            .toolbar(.hidden, for: .navigationBar)
        } else {
            content
                .listStyle(.insetGrouped)
                .contentMargins(.top, BotPageMetrics.topMargin, for: .scrollContent)
                .scrollContentBackground(.hidden)
                .background(Theme.surface.ignoresSafeArea())
                .containerBackground(Theme.surface, for: .navigation)
                .safeAreaInset(edge: .top, spacing: 0) {
                    if TopAccessory.self != EmptyView.self {
                        topAccessory
                    }
                }
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
        }
    }
}

enum BotPageMetrics {
    /// Above a page's first section (the list's own default is ~20pt more).
    static let topMargin: CGFloat = 4
}

/// A hidden thread's transcript, read-only (work.rs `render_thread`): what
/// the workspace did there, under what owns it.
struct BotThreadPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelClose) private var rightPanelClose
    @Environment(\.rightPanelIsSubpage) private var isSubpage
    @Environment(\.dismiss) private var dismiss
    let chatId: String
    @State private var scroll = ScrollState()

    var body: some View {
        VStack(spacing: 0) {
            if hostedInGlassPanel {
                RightPanelHeader(
                    title: title,
                    symbol: "bubble.left.and.text.bubble.right",
                    showBack: isSubpage,
                    onBack: isSubpage ? { dismiss() } : nil,
                    closeIdentifier: isSubpage ? "board-close" : "right-panel-close",
                    onClose: rightPanelClose.map { action in { action() } })
            }
            Group {
                if let chat = model.chat(id: chatId), let store = model.sessionStore(for: chat) {
                    TranscriptView(store: store, chatId: chatId, scroll: scroll)
                        .id(ObjectIdentifier(store))
                        // The line the transcript's bottom pad meets while
                        // pinned (matching TopicConversationPage). Without this
                        // report, every geometry callback re-jumped to the last
                        // row and could feed an AttributeGraph layout loop.
                        .safeAreaBar(edge: .bottom, spacing: 0) {
                            Color.clear
                                .frame(height: 0)
                                .onGeometryChange(for: CGFloat.self) {
                                    $0.frame(in: .global).minY
                                } action: { [scroll] new in
                                    scroll.updateInsetTop(new)
                                }
                        }
                        .modifier(RightPanelSessionTrackingModifier(chatId: chatId))
                } else {
                    ContentUnavailableView(
                        "Not on this device yet", systemImage: "bubble.left.and.text.bubble.right",
                        description: Text("The session syncs from the workspace's device."))
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background {
            if !hostedInGlassPanel {
                Theme.bg.ignoresSafeArea()
            }
        }
        .containerBackground(hostedInGlassPanel ? AnyShapeStyle(.clear) : AnyShapeStyle(Theme.bg), for: .navigation)
        .environment(\.commentDrafts, nil)
        .environment(\.transcriptSelectionActions, nil)
        .environment(\.transcriptMessageActions, nil)
        .environment(\.openWorkspace, nil)
        .environment(\.fileReferenceContext, nil)
        .environment(\.fileReferenceSnippet, nil)
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(hostedInGlassPanel ? .hidden : .automatic, for: .navigationBar)
    }

    /// What owns the thread: its work, its routine, the connection asking.
    private var title: String {
        guard let chat = model.chat(id: chatId) else { return "Session" }
        switch chat.bot?.thread {
        case .work(let id)?: return model.data?.work(id: id)?.title ?? chat.displayTitle
        case .routine(let id)?, .routineSession(let id)?:
            return model.data?.routine(id: id)?.name ?? chat.displayTitle
        case .peer(let id)?:
            return model.data?.connection(id: id).map { "Questions from \($0.peer.name)" } ?? chat.displayTitle
        default: return chat.displayTitle
        }
    }
}

/// Leaf modifier observing `RightPanelInteractivityGate` (falling back to
/// `rightPanelInteractive`) so toggling the persistent Right Detail Panel
/// updates session on-screen tracking without re-evaluating `BotThreadPage.body`.
private struct RightPanelSessionTrackingModifier: ViewModifier {
    @Environment(\.rightPanelInteractivityGate) private var gate
    @Environment(\.rightPanelInteractive) private var fallbackInteractive
    let chatId: String

    private var isInteractive: Bool {
        gate?.isInteractive ?? fallbackInteractive
    }

    func body(content: Content) -> some View {
        content.trackSessionOnScreen(isInteractive ? chatId : nil)
    }
}
