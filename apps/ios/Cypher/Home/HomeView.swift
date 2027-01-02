// Home — the mobile & tablet shell.
//
// On compact widths (`< 520pt`, iPhone and Duo folded outer), Home stays a fast
// single-column `NavigationStack` with every session in one inset-grouped list
// under time headings (Now, Today, Yesterday, …) and `HomeModeSwitch` at top
// left.
//
// On tablet and unfolded foldable widths (`>= 520pt`, `.portraitOverlay`,
// `.twoColumn`, `.threeColumn`), Home mounts `TabletShellView`: a desktop-
// parity 3-zone shell (Left Sidebar with unified `ContextSwitcher`, Center Main
// Canvas hosting `DetailColumn`, and Right Detail Panel) driven purely by
// usable container width (`AdaptiveShellTier`). One `path` backs all tiers so
// resizing across thresholds preserves navigation state.

import SwiftUI

struct HomeView: View {
    @Environment(AppModel.self) private var model
    @State private var path: [Route] = []
    /// Width-driven 3-zone shell state for non-compact tiers.
    @State private var shell = TabletShellController()
    /// The open session's Files, Changes, side chat, or workspace board,
    /// rendered inside `TabletShellView`'s right zone on tablet tiers.
    @State private var inspector = DetailInspector()
    /// Full-window metrics for iPhone Duo's vertical bar strip (`.none` on iPad).
    @State private var duoVerticalRail: DuoVerticalRailMetrics = .none
    /// Hosts active canvas actions inside iPhone Duo's right vertical bar.
    @State private var verticalRailHost = DuoVerticalRailHost()
    /// Tracks window size so `DuoVerticalBarMetricsProbe` re-reads on rotation.
    @State private var shellSize: CGSize = .zero
    @State private var showNewSpace = false
    @State private var showSettings = false
    @State private var showNotifications = false
    @State private var showPermissions = false
    @State private var showProviders = false
    @State private var showPairing = false
    @State private var showEncryption = false
    @State private var showMemory = false
    /// Which list Home shows; kept across launches.
    @AppStorage(HomeMode.storageKey) private var mode: HomeMode = .sessions
    /// Last workspace selected on tablet; kept across launches.
    @AppStorage(HomeMode.lastWorkspaceStorageKey) private var lastWorkspaceId = ""
    /// Last non-workspace route shown in Sessions mode on tablet so switching
    /// back from a Workspace restores it when still available.
    @State private var lastSessionRoute: Route?
    /// A workspace's settings (or a new one's, with a nil id).
    @State private var botSettings: BotSettingsTarget?
    /// A workspace the settings sheet created: opened once it's gone.
    @State private var createdBot: String?
    /// A workspace moved to another host from settings: switch stale routes once gone.
    @State private var migratedBot: MigrateBotReply?
    @State private var deletingBot: Bot?
    /// Why a workspace delete from its row didn't go through.
    @State private var botError: String?
    @State private var actions = SessionActions()
    /// The in-flight notification navigation (see `scheduleNotificationNavigation`).
    @State private var notificationTask: Task<Void, Never>?
    /// When `path` last changed — a push/pop is likely still animating for a
    /// moment afterwards, and a notification route must not land on top of it.
    @State private var lastPathChangeAt: TimeInterval = 0
    /// The stack's UINavigationController, for `isBetweenScreens`: the only
    /// honest signal that a push/pop (incl. an interactive back swipe) is
    /// still in flight or taken and not yet started — SwiftUI reports a
    /// UIKit-driven pop only once it has finished.
    @State private var navigation = NavigationProbe()
    // "" = All. Sticky across launches; falls back to All if the device's
    // projects are gone.
    @StoredSessionListOptions private var listOptions
    /// The project chips' choice. Session-transient: a narrowed list left
    /// over from last time is how sessions go missing.
    @State private var scope: SessionScope = .all
    @State private var query = ""
    @FocusState private var searchFocused: Bool
    /// The search field has scrolled away: the toolbar offers search instead.
    @State private var searchTucked = false
    /// Bumped by the toolbar's search button or ⌘F: scroll back to the field.
    @State private var searchRequests = 0
    /// Defers search focus until a slide-over sidebar drawer finishes mounting.
    @State private var pendingSearchFocus = false

    /// Registry rows a pending notification may be waiting on: chats,
    /// workspaces, and whole-doc topic segments, so late-hydrating rows
    /// re-trigger the navigation attempt.
    private var chatsKey: String {
        model.allChats.map { "\($0.id):\($0.spaceId ?? ""):\($0.archived ? 1 : 0)" }.joined()
            + model.bots.map { "|\($0.id):\($0.chatId)" }.joined()
            + model.botRecords.segments.map { "#\($0.botId):\($0.chatId):\($0.state.rawValue)" }.joined()
    }

    /// The chat the top of the stack shows, reported as viewed: a session,
    /// or a workspace's currently focused open topic chat.
    private func viewedChat(_ route: Route?) -> String? {
        switch route {
        case .chat(let id): id
        case .bot(let id): model.bot(id: id).map { model.focusedTopicChatId(for: $0) }
        default: nil
        }
    }

    private var botsKey: String {
        model.bots.map(\.id).joined(separator: "|")
    }

    /// True on `.portraitOverlay`, `.twoColumn`, and `.threeColumn`.
    /// Derived from `shellSize` (not `shell.tier`) so toggling left/right
    /// panels never invalidates `HomeView.body`.
    private var isTablet: Bool { AdaptiveShellTier(usableWidth: shellSize.width).isTabletShell }

    /// The workspace currently represented in the tablet `ContextSwitcher`.
    private var activeWorkspace: Bot? {
        guard
            let id = HomeMode.resolvedWorkspaceId(
                pathRoot: path.first, persistedId: lastWorkspaceId, botIds: model.bots.map(\.id))
        else { return nil }
        return model.bot(id: id)
    }

    // `body` is split into layers (shell → sheets → lifecycle) so each
    // type-checks on its own: as one expression it timed out on CI's older
    // Xcode ("unable to type-check this expression in reasonable time").
    var body: some View {
        withLifecycle
            .focusedSceneValue(\.homeCommands, commands)
    }

    private var measuredShell: some View {
        ZStack {
            GeometryReader { proxy in
                let tier = AdaptiveShellTier(usableWidth: proxy.size.width)
                let occlusionInsets = proxy.duoOcclusionInsets()
                Group {
                    if tier.isTabletShell {
                        tabletLayout(tier: tier, occlusionInsets: occlusionInsets)
                    } else {
                        compactLayout(occlusionInsets: occlusionInsets)
                    }
                }
                .environment(\.adaptiveShellTier, tier)
                .environment(\.duoOcclusionInsets, occlusionInsets)
                .environment(\.duoVerticalRail, duoVerticalRail)
                .environment(\.duoVerticalRailHost, verticalRailHost)
                .modifier(FullscreenArtifactPresenter(shell: shell))
                .onChange(of: proxy.size, initial: true) { _, size in
                    shellSize = size
                    shell.update(usableWidth: size.width)
                }
                .onChange(of: tier) { oldTier, newTier in
                    handleTierChange(from: oldTier, to: newTier)
                }
                .onAppear {
                    shellSize = proxy.size
                    shell.update(usableWidth: proxy.size.width)
                    shell.onRightPanelClosed = {
                        if inspector.shown { inspector.hide() }
                        shell.clearRightDetail()
                    }
                    shell.onOpenRoute = { route in
                        open(route)
                    }
                    applyLaunch(tier: tier)
                }
            }

            if isTablet, duoVerticalRail.isActive {
                DuoVerticalRailOverlay(
                    shell: shell,
                    metrics: duoVerticalRail,
                    host: verticalRailHost,
                    onQuickNewSession: mode == .sessions
                        ? composeTarget.map { target in { open(.newSession(spaceId: target.id)) } }
                        : nil
                ) {
                    duoRailAccountMenu
                }
                .ignoresSafeArea()
            }
        }
        .background {
            DuoVerticalBarMetricsProbe(layoutTrigger: shellSize) { metrics in
                duoVerticalRail = metrics
            }
            .allowsHitTesting(false)
            ShellInspectorSyncBridge(shell: shell, inspector: inspector)
            ActiveViewedChatBridge(activeRoute: path.last)
            WorkspaceTopicPreloadBridge(botId: preloadWorkspaceId)
        }
    }

    private var preloadWorkspaceId: String? {
        if case .bot(let id) = path.last { return id }
        return isTablet && mode == .workspaces ? activeWorkspace?.id : nil
    }

    private func compactLayout(occlusionInsets: OcclusionInsets) -> some View {
        NavigationStack(path: $path) {
            compactSessionList(occlusionInsets: occlusionInsets)
                .navigationTitle(mode.title)
                .navigationSubtitle(subtitle)
                .navigationBarTitleDisplayMode(.large)
                .toolbar { homeToolbar }
                .navigationDestination(for: Route.self) { RouteDestination(route: $0, path: $path) }
                .background(NavigationProbeView(probe: navigation))
        }
    }

    private func tabletLayout(tier: AdaptiveShellTier, occlusionInsets: OcclusionInsets) -> some View {
        TabletShellView(
            shell: shell,
            liveTier: tier,
            inspector: inspector,
            occlusionInsets: occlusionInsets,
            sidebarAmbientHue: mode == .workspaces ? BotStyle.hue(activeWorkspace?.color) : nil
        ) {
            tabletSidebarHeader
        } sidebarContent: {
            tabletSidebarContent
        } canvas: {
            DetailColumn(path: $path, probe: navigation, inspectorHost: inspector) {
                detailPlaceholder
            }
            .environment(
                \.openArtifact,
                OpenArtifactAction { page, shelf in
                    shell.openArtifact(page, shelf: shelf)
                }
            )
        } rightPanel: { target, inspectorContent, warmShell in
            RightDetailHost(
                shell: shell,
                target: target,
                inspectorContent: inspectorContent,
                warmShell: warmShell,
                onOpenRoute: open)
        }
        .environment(\.tabletShell, shell)
        .onAppear {
            if inspector.shown || shell.rightDetailTarget != nil {
                shell.setRightPanelOpen(true)
            }
        }
    }

    @ViewBuilder
    private var tabletSidebarContent: some View {
        if mode == .workspaces {
            WorkspaceSidebarBoard(
                bot: activeWorkspace,
                shell: shell,
                onNewWorkspace: {
                    shell.closeLeftDrawer()
                    botSettings = BotSettingsTarget(botId: nil)
                })
        } else {
            ProjectSidebarList(
                selectedRoute: path.first,
                query: $query,
                searchFocused: $searchFocused,
                searchRequests: searchRequests,
                pendingSearchFocus: $pendingSearchFocus,
                actions: actions,
                onOpen: openFromSidebar,
                onNewSpace: { showNewSpace = true }
            ) {
                composeMenu
            }
            .sessionActionPrompts(actions) { deleted in
                if path.first == .chat(deleted.id) {
                    path = []
                }
            }
        }
    }

    private var tabletSidebarHeader: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                ContextSwitcher(
                    mode: mode,
                    activeWorkspace: activeWorkspace,
                    onSelectSessions: selectSessionsContext,
                    onSelectWorkspace: selectWorkspaceContext,
                    onNewWorkspace: {
                        shell.closeLeftDrawer()
                        botSettings = BotSettingsTarget(botId: nil)
                    })
                Spacer(minLength: 4)
                HStack(spacing: 4) {
                    if mode == .workspaces {
                        newWorkspaceButton
                            .font(.system(size: 15, weight: .medium))
                            .frame(width: 30, height: 30)
                            .contentShape(Rectangle())
                            .hoverEffect(.highlight)
                    }
                    if !duoVerticalRail.isActive {
                        tabletAccountMenu
                    }
                }
                .buttonStyle(.plain)
                .foregroundStyle(Theme.textMuted)
            }
            if !model.connected && model.demo == nil {
                HStack(spacing: 6) {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(Theme.textFaint)
                    Text("Connecting…")
                        .font(Theme.sans(11.5, weight: .medium, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .lineLimit(1)
                }
                .padding(.leading, 4)
                .accessibilityIdentifier("tablet.connectingStatus")
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 6)
        .frame(minHeight: TabletCanvasHeader<EmptyView, EmptyView>.minHeight)
    }

    // MARK: Keyboard commands

    private var commands: HomeCommands {
        HomeCommands(
            newSession: composeTarget.map { target in { open(.newSession(spaceId: target.id)) } },
            newProject: { showNewSpace = true },
            search: search,
            step: stepSession)
    }

    /// ⌘F: back to the list's search field, focused.
    private func search() {
        if isTablet {
            guard mode == .sessions else { return }
            shell.openLeftSidebar()
        } else if !path.isEmpty {
            path = []
        }
        pendingSearchFocus = true
        searchRequests += 1
    }

    /// The previous / next session in the visible sidebar's order, from the
    /// open one (or from the list's end when none is).
    private func stepSession(_ delta: Int) {
        let options = effectiveOptions
        let chatIds: [String]
        if isTablet {
            let snapshot = ProjectSidebarGrouping.build(
                spaces: model.spaces,
                activeChats: model.activeChats,
                options: options,
                query: query,
                now: nowMs(),
                indicator: model.indicator(for:),
                deviceName: model.deviceName,
                deviceOnline: model.deviceOnline)
            chatIds = snapshot.orderedSessionIds
        } else {
            chatIds = options.sections(
                listedChats(options), now: Date(), indicator: model.indicator(for:), deviceName: model.deviceName
            ).flatMap(\.chats).map(\.id)
        }
        guard !chatIds.isEmpty else { return }
        let current: String? = {
            if case .chat(let id) = isTablet ? path.first : path.last { return id }
            return nil
        }()
        let target: Int
        if let index = current.flatMap({ id in chatIds.firstIndex(of: id) }) {
            target = min(max(index + delta, 0), chatIds.count - 1)
        } else {
            target = delta > 0 ? 0 : chatIds.count - 1
        }
        let route = Route.chat(chatIds[target])
        if isTablet {
            if mode != .sessions || shell.rightDetailTarget?.isArtifact == true {
                shell.closeRightDetail()
            }
            mode = .sessions
            lastSessionRoute = route
        }
        if path != [route] { path = [route] }
    }

    /// The detail column with nothing selected.
    @ViewBuilder private var detailPlaceholder: some View {
        VStack(spacing: 0) {
            if isTablet {
                TabletCanvasHeader(shell: shell) {
                    CanvasHeaderTitle(title: mode.title)
                }
            }
            Group {
                if mode == .workspaces {
                    ContentUnavailableView {
                        Label("No Workspace Selected", systemImage: HomeMode.workspaces.symbol)
                    } description: {
                        Text("Pick a workspace from the list, or create a new one.")
                    } actions: {
                        Button("New Workspace") { botSettings = BotSettingsTarget(botId: nil) }
                            .buttonStyle(.glass)
                            .disabled(model.devices.isEmpty)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.bg.ignoresSafeArea())
                } else {
                    sessionPlaceholder
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .toolbar(isTablet ? .hidden : .automatic, for: .navigationBar)
    }

    private var sessionPlaceholder: some View {
        ContentUnavailableView {
            Label("No Session Selected", systemImage: "bubble.left.and.bubble.right")
        } description: {
            Text("Pick a session from the list, or start a new one.")
        } actions: {
            if let target = composeTarget {
                Button("New Session") { open(.newSession(spaceId: target.id)) }
                    .buttonStyle(.glass)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.bg.ignoresSafeArea())
    }

    /// Open a route from Home: pushed on compact phones, the center canvas's
    /// new root on tablet tiers (as the desktop sidebar replaces the tab).
    private func open(_ route: Route) {
        if isTablet {
            switch route {
            case .bot(let id):
                if shell.rightDetailTarget?.botId != id {
                    shell.closeRightDetail()
                }
                mode = .workspaces
                lastWorkspaceId = id
            case .chat, .space:
                if shell.rightDetailTarget != nil {
                    shell.closeRightDetail()
                }
                mode = .sessions
                lastSessionRoute = route
            case .newSession, .quickChat:
                if shell.rightDetailTarget != nil {
                    shell.closeRightDetail()
                }
                mode = .sessions
            }
            path = [route]
            if shell.isLeftSidebarDrawer {
                shell.closeLeftDrawer()
            }
        } else {
            path.append(route)
        }
    }

    private func openFromSidebar(_ route: Route) {
        open(route)
    }

    private func selectSessionsContext() {
        if shell.rightDetailTarget != nil {
            shell.closeRightDetail()
        }
        mode = .sessions
        if case .bot = path.first {
            if let restored = validSessionRoute(lastSessionRoute) {
                path = [restored]
            } else {
                path = []
            }
        }
    }

    private func selectWorkspaceContext(_ bot: Bot) {
        if shell.rightDetailTarget?.botId != bot.id {
            shell.closeRightDetail()
        }
        mode = .workspaces
        lastWorkspaceId = bot.id
        path = [.bot(bot.id)]
        if shell.isLeftSidebarDrawer {
            shell.closeLeftDrawer()
        }
    }

    private func selectDefaultWorkspaceIfNeeded() {
        guard
            let id = HomeMode.resolvedWorkspaceId(
                pathRoot: path.first, persistedId: lastWorkspaceId, botIds: model.bots.map(\.id))
        else { return }
        lastWorkspaceId = id
        if path.first != .bot(id) {
            path = [.bot(id)]
        }
    }

    private func validSessionRoute(_ route: Route?) -> Route? {
        switch route {
        case .chat(let id):
            return model.chat(id: id) != nil ? .chat(id) : nil
        case .space(let id):
            return model.spaces.contains { $0.id == id } ? .space(id) : nil
        default:
            return nil
        }
    }

    private func handleTierChange(from oldTier: AdaptiveShellTier, to newTier: AdaptiveShellTier) {
        if oldTier.isTabletShell != newTier.isTabletShell {
            navigation.controller = nil
        }
        guard !oldTier.isTabletShell, newTier.isTabletShell else { return }
        switch path.first {
        case .bot(let id):
            mode = .workspaces
            lastWorkspaceId = id
        case .chat, .space:
            mode = .sessions
            lastSessionRoute = path.first
        case nil:
            if mode == .workspaces {
                selectDefaultWorkspaceIfNeeded()
            }
        default:
            break
        }
    }

    private func applyLaunch(tier: AdaptiveShellTier) {
        model.notifications.viewing(viewedChat(path.last))
        if let route = model.launchRoute {
            model.launchRoute = nil
            // Push the whole stack atomically — appending from a child's
            // onAppear mid-transition gets dropped by NavigationStack.
            if case .space(let id) = route, model.launchSheet == "newsession" {
                model.launchSheet = nil
                path = [route, .newSession(spaceId: id)]
            } else {
                path = [route]
            }
            if tier.isTabletShell {
                switch route {
                case .bot(let id):
                    mode = .workspaces
                    lastWorkspaceId = id
                    applyTabletBoardLaunchSheet(botId: id)
                case .chat, .space:
                    mode = .sessions
                    lastSessionRoute = route
                default:
                    mode = .sessions
                }
            }
        } else if tier.isTabletShell, mode == .workspaces, path.isEmpty {
            selectDefaultWorkspaceIfNeeded()
        }
        if model.launchSheet == "newspace" {
            model.launchSheet = nil
            showNewSpace = true
        }
        applyWorkspaceLaunchSheet()
        applyDemoPanelScript()
    }

    /// Animation rig: schedules scripted tablet-shell panel toggles and
    /// transcript reveals (`-demo-panel-script t:action,...`) in demo mode so
    /// panel animations and scroll anchoring can be verified via video capture.
    private func applyDemoPanelScript() {
        guard model.demo != nil, let script = model.launchPanelScript, !script.isEmpty else { return }
        model.launchPanelScript = nil
        for item in script.split(separator: ",") {
            let parts = item.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
            guard parts.count >= 2, let delay = Double(parts[0]), delay >= 0 else { continue }
            let action = parts[1]
            let arg1 = parts.count > 2 ? parts[2] : ""
            let arg2 = parts.count > 3 ? parts[3...].joined(separator: ":") : ""
            Task { @MainActor in
                try? await Task.sleep(for: .seconds(delay))
                switch action {
                case "toggleLeft":
                    shell.toggleLeftSidebar()
                case "openRight":
                    let page = BotPage(launchSpec: "board:\(arg2)", botId: arg1) ?? .needsYou
                    shell.openRightDetail(.botPage(botId: arg1, page: page))
                case "closeRight":
                    shell.closeRightDetail()
                case "reveal":
                    shell.revealTranscriptEntry(arg2, in: arg1)
                case "expandArtifact":
                    if case .artifact(let page) = shell.rightDetailTarget {
                        shell.expandArtifactToFullscreen(page: page, state: shell.rightArtifactState)
                    }
                case "scrollArtifact":
                    let offset = Double(arg1) ?? 120
                    NotificationCenter.default.post(
                        name: .cypherDemoScrollArtifact, object: NSNumber(value: offset))
                default:
                    break
                }
            }
        }
    }

    /// Launch rig on tablet/Duo: `-sheet board[:<spec>]` opens the workspace
    /// page directly in `RightDetailHost` without waiting for a sheet push.
    private func applyTabletBoardLaunchSheet(botId: String) {
        guard model.demo != nil, let sheet = model.launchSheet else { return }
        let spec =
            sheet == "board"
            ? "board:overview"
            : sheet.replacingOccurrences(of: "board:needsYou", with: "board:needs")
        guard let page = BotPage(launchSpec: spec, botId: botId) else { return }
        model.launchSheet = nil
        let effectivePage: BotPage =
            if page == .overview {
                (model.data?.needsYouCount(botId: botId) ?? 0) > 0 ? .needsYou : .activity
            } else {
                page
            }
        shell.openRightDetail(.botPage(botId: botId, page: effectivePage))
    }

    /// Lifecycle, notifications, preloading, and inspector synchronization
    /// shared across compact and tablet tiers.
    private var withLifecycle: some View {
        withSheets
            .onChange(of: path) { _, route in
                lastPathChangeAt = Date().timeIntervalSinceReferenceDate
                let current = viewedChat(route.last)
                if model.notifications.currentChat != current {
                    model.notifications.viewing(current)
                }
                switch route.first {
                case .bot(let id):
                    lastWorkspaceId = id
                case .chat, .space:
                    lastSessionRoute = route.first
                default:
                    break
                }
            }
            // Each list starts from its own top, unsearched; entering Workspace
            // mode on tablet opens the persisted or first workspace right away.
            .onChange(of: mode) { _, newMode in
                query = ""
                searchFocused = false
                if isTablet, newMode == .workspaces {
                    selectDefaultWorkspaceIfNeeded()
                }
            }
            .onChange(of: botsKey) { _, _ in
                if isTablet, mode == .workspaces, path.isEmpty {
                    selectDefaultWorkspaceIfNeeded()
                }
            }
            // Notification taps navigate from `onChange`, NOT a `.task` on
            // this root: `.task` is cancelled while a pushed session covers
            // Home, so a tap taken inside a session was swallowed — and the
            // stale request then fired on the way back, replacing the path
            // in the middle of the pop transition (the reported crash).
            // `onChange` stays live while covered, so the tap opens the
            // session immediately, whichever screen the app was on.
            .onChange(of: model.notifications.pendingNavigation?.id, initial: true) { _, _ in
                scheduleNotificationNavigation()
            }
            .onChange(of: chatsKey) { _, _ in
                scheduleNotificationNavigation()
            }
            .alert("Notification", isPresented: showsNavigationError) {
                Button("OK") { model.notifications.navigationError = nil }
            } message: {
                Text(model.notifications.navigationError ?? "")
            }
            .task(id: preloadKey) {
                model.preloadSessions()
            }
    }

    private func compactSessionList(occlusionInsets: OcclusionInsets) -> some View {
        let options = effectiveOptions
        let chats = listedChats(options)
        let sections = options.sections(
            chats, now: Date(), indicator: model.indicator(for:), deviceName: model.deviceName)
        let statusSlot = ChatRow.needsStatusSlot(chats, in: model)
        // Inside one project the rows name their checkout, not the project.
        let showLocation: Bool = {
            if case .project = currentScope { return false }
            return true
        }()
        return ScrollViewReader { proxy in
            List {
                if !isEmpty {
                    // A row in the list, not `.searchable`: the system
                    // drawer on iOS 26 starts hidden (pull down to show), and
                    // this one should sit under the title until a swipe up
                    // scrolls it away.
                    Section {
                        searchField
                            .id(Self.searchRowId)
                            .listRowInsets(EdgeInsets())
                            .listRowBackground(Color.clear)
                    }
                    .listSectionSpacing(.compact)
                }
                if mode == .workspaces {
                    workspaceRows
                } else {
                    sessionRows(chats: chats, sections: sections, statusSlot: statusSlot, showLocation: showLocation)
                }
            }
            .onScrollGeometryChange(for: Bool.self) { geometry in
                geometry.contentOffset.y + geometry.contentInsets.top > Self.searchTuckOffset
            } action: { _, tucked in
                withAnimation(Motion.fadeQuick) { searchTucked = tucked }
            }
            .onChange(of: searchRequests) { _, _ in
                focusSearch(proxy: proxy)
            }
            .onAppear {
                if pendingSearchFocus {
                    focusSearch(proxy: proxy)
                }
            }
        }
        .padding(.leading, occlusionInsets.leading)
        .padding(.trailing, occlusionInsets.trailing)
        .scrollDismissesKeyboard(.immediately)
        .sessionActionPrompts(actions)
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(Theme.surface.ignoresSafeArea())
        .overlay {
            if isEmpty { emptyState }
        }
    }

    private func focusSearch(proxy: ScrollViewProxy) {
        pendingSearchFocus = false
        withAnimation { proxy.scrollTo(Self.searchRowId, anchor: .top) }
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(350))
            searchFocused = true
        }
    }

    private static let searchRowId = "home-search-row"
    /// About the field's height: past it, the field is under the bar.
    private static let searchTuckOffset: CGFloat = 40

    @ViewBuilder
    private func sessionRows(
        chats: [Chat], sections: [SessionSection], statusSlot: Bool, showLocation: Bool
    ) -> some View {
        // In the list, under the large title: a top safeAreaBar
        // shifted the scroll inset while the title collapsed (the
        // title flickered and slid under the chips) and ran the scroll
        // indicator across them. A header rather than a row: a cell
        // masks its content to the section's corner radius, which
        // clipped the first chip.
        if !isEmpty {
            Section {
            } header: {
                scopeHeader
                    .listRowInsets(EdgeInsets())
                    .textCase(nil)
            }
        }
        if chats.isEmpty && !isEmpty {
            emptyRows
        }
        ForEach(sections) { section in
            Section {
                ForEach(section.chats) { chat in
                    RouteRow(route: .chat(chat.id)) {
                        ChatRow(chat: chat, showLocation: showLocation, statusSlot: statusSlot)
                    }
                    .sessionRowActions(chat)
                }
            } header: {
                if !section.title.isEmpty {
                    ListSectionHeader(title: section.title)
                }
            }
        }
        ArchivedSection(scope: currentScope, query: query, startsOpen: false)
    }

    private var searchField: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(Theme.textMuted)
            TextField(mode == .workspaces ? "Search workspaces" : "Search sessions", text: $query)
                .font(Theme.sans(16, relativeTo: .body))
                .foregroundStyle(Theme.text)
                .focused($searchFocused)
                .submitLabel(.search)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .accessibilityIdentifier("home-search")
            if !query.isEmpty {
                Button {
                    query = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 15))
                        .foregroundStyle(Theme.textFaint)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, 14)
        .frame(minHeight: 40)
        .background(Theme.groupedRow, in: Capsule())
        .contentShape(Capsule())
        .onTapGesture { searchFocused = true }
    }

    private var withSheets: some View {
        measuredShell
            .sheet(isPresented: $showNewSpace) {
                // A new project is for a new session: start one there, and
                // narrow the list to it for the way back.
                NewSpaceSheet { spaceId in
                    scope = .project(spaceId)
                    open(.newSession(spaceId: spaceId))
                }
            }
            .sheet(isPresented: $showSettings) { SettingsSheet() }
            .sheet(isPresented: $showNotifications) { NotificationSettingsView() }
            .sheet(isPresented: $showPermissions) { PermissionSettingsView() }
            .sheet(isPresented: $showProviders) { ProvidersSettingsView() }
            .sheet(isPresented: $showPairing) { PairedDevicesView() }
            .sheet(isPresented: $showEncryption) { EncryptionSettingsView() }
            .sheet(isPresented: $showMemory) { MemorySettingsView() }
            .sheet(
                item: $botSettings,
                onDismiss: {
                    // Open a new workspace once its sheet is gone: a path
                    // change during the dismissal can be dropped.
                    if let id = createdBot {
                        createdBot = nil
                        open(.bot(id))
                    }
                    if let reply = migratedBot {
                        migratedBot = nil
                        path = SessionNavigation.replacingMigratedChat(
                            from: reply.previousChatId, toBotId: reply.bot.id, in: path)
                    }
                }
            ) { target in
                BotSettingsSheet(
                    botId: target.botId,
                    onCreated: { createdBot = $0 },
                    onMigrated: { migratedBot = $0 })
            }
            .botDeletePrompt($deletingBot) { bot in
                Task { @MainActor in
                    do {
                        try await model.workspaceData().deleteBot(botId: bot.id)
                        // Leave its screen only once it's gone (tablet keeps
                        // it open as the canvas root).
                        if let ix = path.firstIndex(of: .bot(bot.id)) { path = Array(path.prefix(ix)) }
                        if isTablet, mode == .workspaces, path.isEmpty {
                            selectDefaultWorkspaceIfNeeded()
                        }
                    } catch {
                        botError = error.localizedDescription
                    }
                }
            }
            .alert(
                "Couldn't delete the workspace",
                isPresented: Binding(get: { botError != nil }, set: { if !$0 { botError = nil } })
            ) {
                Button("OK", role: .cancel) {}
            } message: {
                Text(botError ?? "")
            }
    }

    @ToolbarContentBuilder
    private var homeToolbar: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            HomeModeSwitch(mode: $mode, needs: model.data?.needsYouTotal ?? 0)
        }
        .duoAxisBehavior(.verticalPreferred)
        if mode == .sessions {
            ToolbarItem(placement: .topBarLeading) {
                SessionListMenu(showsDevice: true)
            }
            .duoAxisBehavior(.verticalPreferred)
        }
        // The search field scrolled away: search from here instead. Tinted
        // while a search is narrowing the list.
        if searchTucked {
            ToolbarItem(placement: .topBarLeading) {
                Button {
                    searchRequests += 1
                } label: {
                    Image(systemName: "magnifyingglass")
                }
                .tint(searching ? Theme.accent : nil)
                .accessibilityLabel("Search")
                .accessibilityIdentifier("search-button")
            }
            .duoAxisBehavior(.verticalPreferred)
        }
        ToolbarItem(placement: .topBarTrailing) {
            accountMenu
        }
        // The picture is the button, not a picture in a glass circle.
        .sharedBackgroundVisibility(model.profile == nil ? .automatic : .hidden)
        .duoAxisBehavior(.verticalPreferred)
        // Account and New are unrelated: separate glass groups.
        ToolbarSpacer(.fixed, placement: .topBarTrailing)
        ToolbarItem(placement: .topBarTrailing) {
            if mode == .workspaces {
                newWorkspaceButton
            } else {
                composeMenu
            }
        }
        .duoAxisBehavior(.verticalPreferred)
    }

    private var showsNavigationError: Binding<Bool> {
        Binding(
            get: { model.notifications.navigationError != nil },
            set: { if !$0 { model.notifications.navigationError = nil } }
        )
    }

    /// Sessions to preload: re-run when the visible set changes.
    private var preloadKey: String {
        model.activeChats.map(\.id).joined()
    }

    // MARK: Notification navigation

    /// Resolve the pending notification into a route, once the chat row (a
    /// workspace's: its bot row) is known (`notificationTarget`; `chatsKey`
    /// re-triggers on late hydration; 12s later it gives
    /// up with a notice). The request is consumed before `path` changes so
    /// nothing can replay it, and the assignment waits out a push/pop that
    /// is still animating — a path replaced mid-transition is undefined.
    private func scheduleNotificationNavigation() {
        guard let pending = model.notifications.pendingNavigation else { return }
        notificationTask?.cancel()
        notificationTask = Task { @MainActor in
            let since = Date().timeIntervalSinceReferenceDate - lastPathChangeAt
            if since < Self.transitionGrace {
                try? await Task.sleep(for: .seconds(Self.transitionGrace - since))
            } else {
                await Task.yield()
            }
            // A user-driven pop (Back, or the edge swipe) is invisible to
            // SwiftUI until it ends; never replace the path underneath it.
            var waited: TimeInterval = 0
            while navigation.transitioning, waited < 3 {
                try? await Task.sleep(for: .milliseconds(50))
                waited += 0.05
            }
            if waited > 0 {
                // Let SwiftUI fold the finished UIKit transition into `path`
                // before the route is computed from it.
                try? await Task.sleep(for: .milliseconds(80))
            }
            guard !Task.isCancelled, model.notifications.pendingNavigation?.id == pending.id else { return }
            guard pending.scope == model.notifications.scope else {
                model.notifications.pendingNavigation = nil
                return
            }
            if let target = model.data?.notificationTarget(pending) {
                let route = SessionNavigation.openingNotification(route: target.route, in: path, split: isTablet)
                model.notifications.pendingNavigation = nil
                if case .workspace(let botId, let chatId, _) = target,
                    let bot = model.bot(id: botId),
                    model.focusedTopicChatId(for: bot) != chatId
                {
                    model.selectWorkspaceTopic(botId: botId, chatId: chatId)
                }
                if isTablet {
                    switch target.route {
                    case .bot(let botId):
                        mode = .workspaces
                        lastWorkspaceId = botId
                    case .chat where route.first == target.route:
                        mode = .sessions
                        lastSessionRoute = target.route
                    default:
                        break
                    }
                    if shell.isLeftSidebarDrawer {
                        shell.closeLeftDrawer()
                    }
                }
                if route != path { path = route }
                model.notifications.viewing(target.chatId)
                // The workspace's screen opens its board at the item once
                // it is frontmost (SessionView `openRequestedBoard`).
                if case .workspace(let botId, _, let page?) = target {
                    model.notifications.pendingBoard = NotificationBoardRequest(botId: botId, page: page)
                }
            } else {
                try? await Task.sleep(for: .seconds(12))
                guard !Task.isCancelled, model.notifications.pendingNavigation?.id == pending.id else { return }
                model.notifications.pendingNavigation = nil
                model.notifications.navigationError =
                    pending.workspaceId == nil
                    ? "This session isn't available in this account."
                    : "This workspace isn't available in this account."
            }
        }
    }

    /// Launch rig: `-sheet encryption` opens Account › Encryption,
    /// `-sheet providers` and `-sheet permissions` Settings › Providers and
    /// Settings › Permissions, `-sheet
    /// memory[:<store>]` opens Memory (the view takes
    /// the store itself), `-sheet bot-new` a new workspace's settings and
    /// `-sheet bot-settings:<botId>` a workspace's. (`-sheet bot-settings`
    /// with `-route bot:<id>` opens on the workspace's screen.)
    private func applyWorkspaceLaunchSheet() {
        guard model.demo != nil, let spec = model.launchSheet else { return }
        if spec == "settings" {
            model.launchSheet = nil
            showSettings = true
        } else if spec == "memory" {
            model.launchSheet = nil
            showMemory = true
        } else if spec == "encryption" {
            model.launchSheet = nil
            showEncryption = true
        } else if spec == "providers" {
            model.launchSheet = nil
            showProviders = true
        } else if spec == "permissions" {
            model.launchSheet = nil
            showPermissions = true
        } else if spec.hasPrefix("memory:") {
            showMemory = true
        } else if spec == "bot-new" {
            model.launchSheet = nil
            botSettings = BotSettingsTarget(botId: nil)
        } else if spec.hasPrefix("bot-settings:") {
            model.launchSheet = nil
            botSettings = BotSettingsTarget(botId: String(spec.dropFirst("bot-settings:".count)))
        }
    }

    /// Longer than a NavigationStack push/pop animation (~0.35s).
    private static let transitionGrace: TimeInterval = 0.6

    // MARK: Chrome

    private var accountMenu: some View {
        Button {
            showSettings = true
        } label: {
            if let profile = model.profile {
                AccountAvatar(profile: profile)
            } else {
                Image(systemName: "person.crop.circle")
            }
        }
        .accessibilityLabel("Account")
        .accessibilityIdentifier("account-menu")
    }

    private var tabletAccountMenu: some View {
        Button {
            showSettings = true
        } label: {
            if let profile = model.profile {
                AccountAvatar(profile: profile, size: 26)
            } else {
                Image(systemName: "person.crop.circle")
                    .font(.system(size: 18, weight: .regular))
            }
        }
        .buttonStyle(.plain)
        .frame(width: 30, height: 30)
        .contentShape(Circle())
        .hoverEffect(.highlight)
        .accessibilityLabel("Account")
        .accessibilityIdentifier("account-menu")
    }

    private var duoRailAccountMenu: some View {
        Button {
            showSettings = true
        } label: {
            Group {
                if let profile = model.profile {
                    AccountAvatar(profile: profile, size: 36)
                } else {
                    Image(systemName: "person.crop.circle")
                        .font(.system(size: 20, weight: .regular))
                        .foregroundStyle(Theme.text)
                }
            }
            .frame(width: 46, height: 46)
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .glassEffect(.regular.interactive(), in: Circle())
        .accessibilityLabel("Account")
        .accessibilityIdentifier("account-menu")
    }

    /// New: a session in the chosen project (else the latest session's),
    /// another project, a quick chat on a device (offline devices are listed
    /// but can't be picked; the host has to make the folder), or a project.
    private var composeMenu: some View {
        let target = composeTarget
        return Menu {
            if let target {
                Button {
                    open(.newSession(spaceId: target.id))
                } label: {
                    Label("New Session", systemImage: "square.and.pencil")
                    Text("\(target.displayName) @ \(model.deviceName(target.deviceId))")
                }
            }
            let others = model.listedSpaces(options: SessionListOptions()).filter { $0.id != target?.id }
            if !others.isEmpty {
                Menu("In Another Project", systemImage: "folder") {
                    ForEach(others) { space in
                        Button {
                            open(.newSession(spaceId: space.id))
                        } label: {
                            Text(space.displayName)
                            Text(model.deviceName(space.deviceId))
                        }
                    }
                }
            }
            Menu("Quick Chat", systemImage: "bubble.left") {
                ForEach(model.devices) { device in
                    Button {
                        open(.quickChat(deviceId: device.id))
                    } label: {
                        Text(device.name)
                        if !model.deviceOnline(device.id) { Text("Offline") }
                    }
                    .disabled(!model.deviceOnline(device.id))
                }
            }
            .disabled(model.devices.isEmpty)
            Divider()
            Button("New Project…", systemImage: "folder.badge.plus") { showNewSpace = true }
        } label: {
            Image(systemName: "square.and.pencil")
        }
        .accessibilityLabel("New")
        .accessibilityIdentifier("compose")
    }

    /// New, in the workspaces list: a new workspace's settings.
    private var newWorkspaceButton: some View {
        Button {
            botSettings = BotSettingsTarget(botId: nil)
        } label: {
            Image(systemName: "plus")
        }
        .disabled(model.devices.isEmpty)
        .accessibilityLabel("New Workspace")
        .accessibilityIdentifier("new-workspace")
    }

    /// The workspaces list: every workspace matching the search (an empty
    /// workspace list says so over the whole screen instead).
    @ViewBuilder private var workspaceRows: some View {
        let bots = model.listedBots(matching: query)
        if bots.isEmpty, !isEmpty {
            Section {
                ContentUnavailableView.search(text: query)
                    .listRowBackground(Color.clear)
            }
        } else {
            WorkspaceSection(
                bots: bots,
                settings: { botSettings = BotSettingsTarget(botId: $0.id) },
                delete: { deletingBot = $0 })
        }
    }

    /// One line, like the sessions': what needs you and what is working,
    /// else how many workspaces there are.
    private var workspacesSubtitle: String {
        var needs = 0
        var working = 0
        var paused = 0
        for bot in model.bots {
            switch model.workspaceRowStatus(bot) {
            case .needsYou(let n): needs += n
            case .working: working += 1
            case .paused: paused += 1
            default: break
            }
        }
        var parts: [String] = []
        if needs > 0 { parts.append(WorkspaceChatText.needsYou(needs)) }
        if working > 0 { parts.append("\(working) working") }
        if paused > 0 { parts.append("\(paused) paused") }
        if !parts.isEmpty { return parts.joined(separator: " · ") }
        let count = model.bots.count
        return count == 1 ? "1 workspace" : "\(count) workspaces"
    }

    /// Where New Session goes: the chosen project, else the latest session's.
    private var composeTarget: Space? {
        if case .project(let id) = currentScope { return model.spaces.first { $0.id == id } }
        return model.activeChats.lazy.compactMap { model.space(for: $0) }.first
            ?? model.listedSpaces(options: SessionListOptions()).first
    }

    /// Always one line, so the large title never jumps: connection state
    /// first, then live activity, then the plain session count.
    private var subtitle: String {
        guard model.connected else { return "Connecting…" }
        if mode == .workspaces { return workspacesSubtitle }
        let activity = ChatIndicator.activitySummary(model.activeChats.map { model.indicator(for: $0) })
        if !activity.isEmpty { return activity.joined(separator: " · ") }
        let count = model.activeChats.count
        return count == 1 ? "1 session" : "\(count) sessions"
    }

    @ViewBuilder private var emptyState: some View {
        if mode == .workspaces {
            ContentUnavailableView {
                Label("No Workspaces Yet", systemImage: HomeMode.workspaces.symbol)
            } description: {
                Text("A workspace looks after the projects you give it: it answers, plans and runs work.")
            } actions: {
                Button("New Workspace") { botSettings = BotSettingsTarget(botId: nil) }
                    .buttonStyle(.glass)
                    .disabled(model.devices.isEmpty)
            }
        } else {
            sessionsEmptyState
        }
    }

    private var sessionsEmptyState: some View {
        SessionsEmptyStateView(devices: model.devices) {
            showNewSpace = true
        }
    }

    // MARK: List

    /// Nothing anywhere yet: no project and no session (no workspace, in
    /// the workspaces list).
    private var isEmpty: Bool {
        mode == .workspaces ? model.bots.isEmpty : model.spaces.isEmpty && model.activeChats.isEmpty
    }

    private var searching: Bool {
        !query.trimmingCharacters(in: .whitespaces).isEmpty
    }

    /// The view menu's options as the list applies them: a vanished
    /// device's filter reads as every device, and a search looks past the
    /// time filter (finding an old session is its point).
    private var effectiveOptions: SessionListOptions {
        var options = listOptions
        if let device = options.device, !model.devices.contains(where: { $0.id == device }) {
            options.device = nil
        }
        if searching { options.activeWithinMins = nil }
        return options
    }

    /// The chips' choice; a vanished project's reads as All.
    private var currentScope: SessionScope {
        if case .project(let id) = scope, !model.spaces.contains(where: { $0.id == id }) { return .all }
        return scope
    }

    /// The sessions in scope that match the search, under the view menu.
    private func listedChats(_ options: SessionListOptions) -> [Chat] {
        let liveSpaceIds = Set(model.spaces.map(\.id))
        let scoped = model.activeChats.filter {
            currentScope.contains($0, liveSpaceIds: liveSpaceIds) && model.matches($0, query: query)
        }
        return model.listed(scoped, options: options)
    }

    /// "All", the projects the view menu lists (in its order; the chosen
    /// one stays even when filtered out), then Quick chats and No project
    /// when they hold listed sessions. Each carries its sessions' status.
    private var chips: [ScopeChip] {
        let options = effectiveOptions
        var spaces = model.listedSpaces(options: options)
        if case .project(let id) = currentScope, !spaces.contains(where: { $0.id == id }),
            let space = model.spaces.first(where: { $0.id == id })
        {
            spaces.append(space)
        }
        // Same-named projects on different devices say which is which.
        let names = Dictionary(grouping: spaces, by: \.displayName)
        var chips = [ScopeChip(scope: .all, title: "All")]
        chips += spaces.map { space in
            let title =
                names[space.displayName, default: []].count > 1
                ? "\(space.displayName) · \(model.deviceName(space.deviceId))" : space.displayName
            return ScopeChip(scope: .project(space.id), title: title, indicator: model.spaceIndicator(space.id))
        }
        for (scope, title, chats) in [
            (SessionScope.quickChats, "Quick chats", model.quickChats),
            (SessionScope.noProject, "No project", model.projectlessChats),
        ] where currentScope == scope || !model.listed(chats, options: options).isEmpty {
            let indicator = ChatIndicator.projectSummary(chats.map { model.indicator(for: $0) })
            chips.append(ScopeChip(scope: scope, title: title, indicator: indicator))
        }
        return chips
    }

    /// The chips, and under them the chosen project's place and the way to
    /// its own page.
    private var scopeHeader: some View {
        VStack(alignment: .leading, spacing: 10) {
            ScopeChips(
                chips: chips, selection: $scope,
                openProject: { open(.space($0)) },
                newSession: { open(.newSession(spaceId: $0)) })
            if case .project(let id) = currentScope, let space = model.spaces.first(where: { $0.id == id }) {
                HStack(spacing: 8) {
                    Text("\(model.deviceName(space.deviceId)) · \(SpaceView.abbreviatingHome(space.path))")
                        .font(Theme.sans(13, relativeTo: .subheadline))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 8)
                    Button {
                        open(.space(id))
                    } label: {
                        HStack(spacing: 3) {
                            Text("Project")
                            Image(systemName: "chevron.right")
                                .font(.system(size: 11, weight: .semibold))
                        }
                        .font(Theme.sans(13, weight: .medium, relativeTo: .subheadline))
                        .foregroundStyle(Theme.accent)
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("open-project")
                }
            }
        }
    }

    /// Why the list is empty: no search match, the time filter, or a scope
    /// without sessions.
    @ViewBuilder private var emptyRows: some View {
        let liveSpaceIds = Set(model.spaces.map(\.id))
        let inScope = model.activeChats.filter { currentScope.contains($0, liveSpaceIds: liveSpaceIds) }
        if searching {
            // Archived matches still list below; say nothing over them.
            let archivedMatch = model.archivedChats().contains {
                currentScope.contains($0, liveSpaceIds: liveSpaceIds) && model.matches($0, query: query)
            }
            if !archivedMatch {
                Section {
                    ContentUnavailableView.search(text: query)
                        .listRowBackground(Color.clear)
                }
            }
        } else if !inScope.isEmpty && effectiveOptions.activeWithinMins != nil {
            Section { FilteredEmptyState() }
        } else {
            Section {
                ContentUnavailableView {
                    Label("No Sessions", systemImage: "bubble.left.and.bubble.right")
                } description: {
                    Text(inScope.isEmpty ? "Nothing here yet." : "No sessions on this device.")
                } actions: {
                    if case .project(let id) = currentScope {
                        Button("New Session") { open(.newSession(spaceId: id)) }
                            .buttonStyle(.glass)
                    }
                }
                .listRowBackground(Color.clear)
            }
        }
    }
}

/// Zero-UI observer bridge that warms up to `openTopicsSoftCap` open parallel
/// topics (snapshot-only, zero extra ChatRoom sockets) for the active workspace
/// without subscribing `HomeView.body` to `botRecords.segments` changes or
/// `focusedTopicChatByBot`.
private struct WorkspaceTopicPreloadBridge: View {
    @Environment(AppModel.self) private var model
    let botId: String?

    private var preloadKey: String {
        guard let botId else { return "" }
        let openIds = model.visibleAllOpenTopics(of: botId).map(\.chatId).sorted()
        return "\(botId)|\(openIds.joined(separator: ","))"
    }

    var body: some View {
        Color.clear
            .allowsHitTesting(false)
            .task(id: preloadKey) {
                if let botId {
                    model.preloadWorkspaceOpenTopics(botId: botId)
                } else {
                    model.activeWorkspaceId = nil
                }
            }
    }
}

/// Zero-UI observer bridge that keeps `NotificationController.currentChat`
/// synchronized with parallel-topic focus changes without subscribing
/// `HomeView.body` to `model.focusedTopicChatByBot`.
struct ActiveViewedChatBridge: View {
    @Environment(AppModel.self) private var model
    let activeRoute: Route?

    private var activeViewedChat: String? {
        switch activeRoute {
        case .chat(let id): id
        case .bot(let id): model.bot(id: id).map { model.focusedTopicChatId(for: $0) }
        default: nil
        }
    }

    var body: some View {
        Color.clear
            .allowsHitTesting(false)
            .onChange(of: activeViewedChat, initial: true) { _, chatId in
                if model.notifications.currentChat != chatId {
                    model.notifications.viewing(chatId)
                }
            }
    }
}

/// Zero-UI observer bridge that keeps `TabletShellController` and `DetailInspector`
/// synchronized without subscribing `HomeView.body` to `inspector.shown` or
/// `shell.rightDetailTarget`.
private struct ShellInspectorSyncBridge: View {
    let shell: TabletShellController
    let inspector: DetailInspector

    var body: some View {
        Color.clear
            .allowsHitTesting(false)
            .onChange(of: inspector.shown) { _, shown in
                if shown {
                    shell.clearRightDetail()
                    shell.setRightPanelOpen(true)
                } else if shell.rightDetailTarget == nil {
                    shell.setRightPanelOpen(false)
                }
            }
            .onChange(of: shell.rightDetailTarget) { _, target in
                if target != nil {
                    if inspector.shown { inspector.hide() }
                    shell.setRightPanelOpen(true)
                } else if !inspector.shown {
                    shell.setRightPanelOpen(false)
                }
            }
    }
}

/// Presents an artifact expanded from the tablet/Duo Right Detail Panel to full
/// screen without subscribing `HomeView.body` to `shell.fullscreenArtifact`.
private struct FullscreenArtifactPresenter: ViewModifier {
    let shell: TabletShellController

    func body(content: Content) -> some View {
        content.fullScreenCover(
            item: Binding(
                get: { shell.fullscreenArtifact },
                set: { if $0 == nil { shell.dismissFullscreenArtifact() } }
            )
        ) { session in
            ArtifactViewer(
                page: session.page,
                shelf: session.shelf,
                hostedInRightPanel: false,
                initialState: session.initialState,
                onClose: { shell.dismissFullscreenArtifact() },
                onCollapseToRightPanel: (session.canCollapseToRightPanel && shell.tier.isTabletShell)
                    ? { page, state in
                        shell.collapseFullscreenArtifact(page: page, state: state)
                    }
                    : nil)
        }
    }
}
