// Desktop-parity Workspace Mode left sidebar for tablet/Duo tiers
// (`crates/ui/src/shell/bots/board.rs`, `needs.rs`, `work.rs`, `schedule.rs`,
// `network.rs`, & `shortcuts.rs`): displays the active workspace's five live
// cards directly in the left sidebar (Needs you, Work, Routines, Projects +
// workspace-started sessions, Connections) with in-place `N more` / `Show less`
// expansion, a subtle neutral elevated plate on the card owning the open
// right-panel item, and a pinned wrapping Shortcuts footer.

import SwiftUI

// MARK: - Shared sidebar primitives

/// Subtle neutral elevated plate applied ONLY to the sidebar card owning the
/// active selection or right-panel item (no colored frames or glowing borders).
struct SidebarCardPlate: ViewModifier {
    let isFocused: Bool

    func body(content: Content) -> some View {
        content
            .background {
                if isFocused {
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(
                            Theme.adaptive(
                                light: Color.white.opacity(0.64),
                                dark: Color.white.opacity(0.085))
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .strokeBorder(
                                    Theme.adaptive(
                                        light: Color.black.opacity(0.06),
                                        dark: Color.white.opacity(0.10)),
                                    lineWidth: 0.5)
                        )
                        .shadow(color: Color.black.opacity(0.04), radius: 3, x: 0, y: 1)
                }
            }
    }
}

extension View {
    func sidebarCardPlate(isFocused: Bool) -> some View {
        modifier(SidebarCardPlate(isFocused: isFocused))
    }

    /// Isolates `shell.isRightPanelOpen` / `shell.rightDetailTarget` focus
    /// tracking to this card's background plate so toggling the right panel
    /// never invalidates `WorkspaceSidebarBoard.body`.
    func sidebarFocusedCardPlate(
        card: WorkspaceBoardCard,
        botId: String,
        drawn: Set<WorkspaceBoardCard>,
        shell: TabletShellController
    ) -> some View {
        modifier(SidebarFocusedCardPlate(card: card, botId: botId, drawn: drawn, shell: shell))
    }

    /// Isolates row-selection highlight & trait observation from
    /// `WorkspaceSidebarBoard.body`.
    func sidebarRowSelectionPlate(
        target: RightDetailTarget?,
        shell: TabletShellController,
        cornerRadius: CGFloat = 8
    ) -> some View {
        modifier(SidebarRowSelectionPlate(target: target, shell: shell, cornerRadius: cornerRadius))
    }
}

@MainActor
private func isSidebarCardFocused(
    _ card: WorkspaceBoardCard,
    botId: String,
    drawn: Set<WorkspaceBoardCard>,
    shell: TabletShellController,
    model: AppModel
) -> Bool {
    guard shell.isRightPanelOpen, let activeTarget = shell.rightDetailTarget, activeTarget.botId == botId else {
        return false
    }
    let wanted = WorkspaceBoardCard.cardOf(
        activeTarget,
        threadKind: { chatId in model.chat(id: chatId)?.botThread },
        isScopedRoutine: { id in model.data?.routine(id: id)?.scope == .topic })
    return WorkspaceBoardCard.focusedCard(wanted: wanted, drawn: drawn) == card
}

private struct SidebarFocusedCardPlate: ViewModifier {
    @Environment(AppModel.self) private var model
    let card: WorkspaceBoardCard
    let botId: String
    let drawn: Set<WorkspaceBoardCard>
    let shell: TabletShellController

    func body(content: Content) -> some View {
        let isFocused = isSidebarCardFocused(card, botId: botId, drawn: drawn, shell: shell, model: model)
        content.sidebarCardPlate(isFocused: isFocused)
    }
}

private struct SidebarCardTitle: View {
    @Environment(AppModel.self) private var model
    let title: String
    let card: WorkspaceBoardCard
    let botId: String
    let drawn: Set<WorkspaceBoardCard>
    let shell: TabletShellController

    var body: some View {
        let isFocused = isSidebarCardFocused(card, botId: botId, drawn: drawn, shell: shell, model: model)
        Text(title)
            .font(Theme.sans(12.5, weight: isFocused ? .semibold : .medium, relativeTo: .footnote))
            .foregroundStyle(Theme.text)
    }
}

private struct SidebarRowSelectionPlate: ViewModifier {
    let target: RightDetailTarget?
    let shell: TabletShellController
    let cornerRadius: CGFloat

    func body(content: Content) -> some View {
        let isSelected = target != nil && shell.isRightPanelOpen && shell.rightDetailTarget == target
        content
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

private struct SidebarSelectableRowTitle: View {
    let text: String
    let target: RightDetailTarget?
    let shell: TabletShellController
    var size: CGFloat = 12.5
    var relativeTo: Font.TextStyle = .footnote
    var emphasize = false
    var unselectedColor: Color = Theme.text.opacity(0.86)
    var fillWidth = true

    var body: some View {
        let isSelected = target != nil && shell.isRightPanelOpen && shell.rightDetailTarget == target
        let active = isSelected || emphasize
        Text(text)
            .font(Theme.sans(size, weight: active ? .medium : .regular, relativeTo: relativeTo))
            .foregroundStyle(active ? Theme.text : unselectedColor)
            .lineLimit(1)
            .frame(maxWidth: fillWidth ? .infinity : nil, alignment: .leading)
    }
}

/// Left-aligned plain muted text toggle (`N more` / `Show less`) that expands
/// a sidebar list in place with NO hover/tap background box or pill
/// (`board.rs` `more_label`).
struct SidebarMoreRow: View {
    let label: String
    var leadingInset: CGFloat = 31
    var identifier: String? = nil
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(label)
                .font(Theme.sans(11.5, weight: .medium, relativeTo: .caption))
                .foregroundStyle(Theme.textFaint)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.leading, leadingInset)
                .padding(.trailing, 8)
                .padding(.vertical, 5)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(identifier ?? "")
    }
}

/// Wrapping horizontal flow layout for compact neutral shortcut chips in the
/// pinned Shortcuts footer.
struct WrappingFlowLayout: Layout {
    var horizontalSpacing: CGFloat = 6
    var verticalSpacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard !subviews.isEmpty else { return .zero }
        let maxWidth = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? .infinity
        var lineWidth: CGFloat = 0
        var lineHeight: CGFloat = 0
        var totalWidth: CGFloat = 0
        var totalHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(
                ProposedViewSize(width: maxWidth.isFinite ? maxWidth : nil, height: nil))
            if lineWidth > 0, lineWidth + horizontalSpacing + size.width > maxWidth {
                totalWidth = max(totalWidth, lineWidth)
                totalHeight += lineHeight + verticalSpacing
                lineWidth = size.width
                lineHeight = size.height
            } else {
                lineWidth = lineWidth == 0 ? size.width : lineWidth + horizontalSpacing + size.width
                lineHeight = max(lineHeight, size.height)
            }
        }
        totalWidth = max(totalWidth, lineWidth)
        totalHeight += lineHeight
        let resolvedWidth = maxWidth.isFinite ? maxWidth : totalWidth
        return CGSize(width: resolvedWidth, height: totalHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        guard !subviews.isEmpty else { return }
        var x = bounds.minX
        var y = bounds.minY
        var lineHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(ProposedViewSize(width: bounds.width, height: nil))
            let clampedWidth = min(size.width, bounds.width)
            if x > bounds.minX, x + clampedWidth > bounds.maxX {
                x = bounds.minX
                y += lineHeight + verticalSpacing
                lineHeight = 0
            }
            subview.place(
                at: CGPoint(x: x, y: y),
                anchor: .topLeading,
                proposal: ProposedViewSize(width: clampedWidth, height: size.height))
            x += clampedWidth + horizontalSpacing
            lineHeight = max(lineHeight, size.height)
        }
    }
}

// MARK: - Workspace Mode Left Sidebar

struct WorkspaceSidebarBoard: View {
    @Environment(AppModel.self) private var model
    let bot: Bot?
    let shell: TabletShellController
    let onNewWorkspace: () -> Void

    @State private var expanded: Set<String> = []
    @State private var collapsed: Set<WorkspaceBoardCard> = []
    @State private var actions = BotActionRunner()
    @State private var sessionActions = SessionActions()
    @State private var deletingRoutine: BotRoutine?
    @State private var confirmNewTopicBotId: String?

    /// Leading text inset shared by rows and `SidebarMoreRow` inside cards:
    /// row horizontal pad (8) + mark slot (15) + mark gap (8) = 31pt.
    private static let rowMarkWidth: CGFloat = 15
    private static let rowMarkGap: CGFloat = 8
    private static let rowHorizontalPad: CGFloat = 8
    private static let textColumnInset: CGFloat = rowHorizontalPad + rowMarkWidth + rowMarkGap

    var body: some View {
        Group {
            if let bot, let data = model.data {
                boardContent(bot: bot, data: data)
            } else {
                emptyWorkspacesState
            }
        }
        .botActionAlert(actions)
        .routineDeleteConfirmation($deletingRoutine, runner: actions)
        .confirmationDialog(
            "Start a new topic?",
            isPresented: Binding(
                get: { confirmNewTopicBotId != nil },
                set: { if !$0 { confirmNewTopicBotId = nil } }),
            titleVisibility: .visible,
            presenting: confirmNewTopicBotId
        ) { botId in
            Button("New Topic") {
                actions.run {
                    _ = try await model.openWorkspaceTopic(botId: botId)
                    shell.closeLeftDrawer()
                }
            }
        } message: { _ in
            Text("Open a new parallel topic in this workspace.")
        }
        .sessionActionPrompts(sessionActions) { deleted in
            if case .session(let chatId, _) = shell.rightDetailTarget, chatId == deleted.id {
                shell.closeRightDetail()
            }
        }
    }

    private func boardContent(bot: Bot, data: any WorkspaceData) -> some View {
        let tree = data.chatTree
        let notice = data.boardNotice(bot)
        let needRows = data.boardNeedRows(bot, tree: tree)
        let projects = data.boardProjects(bot)
        let archivedTopicsList = data.archivedTopics(of: bot.id)
        let shortcuts = data.shortcuts(of: bot.id)

        var drawn = Set<WorkspaceBoardCard>([.topics, .routines, .connections, .history])
        if !needRows.isEmpty { drawn.insert(.needs) }
        if !projects.isEmpty { drawn.insert(.projects) }

        return VStack(spacing: 0) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    if let notice {
                        noticeBanner(notice, bot: bot)
                    }

                    // MARK: Upper Zone — Aggregated Needs you + Open Topics & 2-level child spine
                    if !needRows.isEmpty {
                        needsYouCard(rows: needRows, bot: bot, drawn: drawn)
                    }
                    SidebarTopicsCard(
                        bot: bot,
                        data: data,
                        tree: tree,
                        drawn: drawn,
                        shell: shell,
                        isCollapsed: collapsed.contains(.topics),
                        actionsBusy: actions.busy,
                        onToggleCollapsed: {
                            withAnimation(Motion.collapse) {
                                if collapsed.remove(.topics) == nil {
                                    collapsed.insert(.topics)
                                }
                            }
                        },
                        onNewTopic: { confirmNewTopicBotId = bot.id },
                        onArchiveTopic: { chatId in
                            actions.runConcurrent {
                                _ = try await model.archiveWorkspaceTopic(botId: bot.id, chatId: chatId)
                            }
                        },
                        onToggleRightDetail: toggle)

                    // Subtle zone boundary separating Active Topics from Workspace Base.
                    Rectangle()
                        .fill(Theme.border.opacity(0.45))
                        .frame(height: 0.5)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 2)

                    // MARK: Lower Zone — Standing Routines, Projects, Connections, History
                    routinesCard(bot: bot, data: data, drawn: drawn)
                    if !projects.isEmpty {
                        projectsCard(projects: projects, bot: bot, drawn: drawn)
                    }
                    connectionsCard(bot: bot, data: data, drawn: drawn)
                    historyCard(bot: bot, data: data, archived: archivedTopicsList, drawn: drawn)
                }
                .padding(.horizontal, 8)
                .padding(.top, 8)
                .padding(.bottom, 12)
            }
            .scrollIndicators(.hidden)

            if !shortcuts.isEmpty {
                Rectangle()
                    .fill(Theme.border.opacity(0.45))
                    .frame(height: 0.5)
                    .padding(.horizontal, 14)
                SidebarShortcutsFooter(
                    shortcuts: shortcuts,
                    send: { request in model.sendWorkspaceShortcutRequest(request, bot: bot) },
                    reorder: { ids in
                        Task { try? await model.workspaceData().orderShortcuts(botId: bot.id, ids: ids) }
                    },
                    delete: { shortcut in
                        Task { try? await model.workspaceData().deleteShortcut(shortcutId: shortcut.id) }
                    })
            }
        }
        .accessibilityIdentifier("workspace-sidebar-board")
    }

    // MARK: - BoardNotice banner

    private func noticeBanner(_ notice: BoardNotice, bot: Bot) -> some View {
        let (symbol, text, tint): (String, String, Color) =
            switch notice {
            case .paused: ("pause.circle", "\(bot.name) is paused", Theme.warning)
            case .offline(let host): ("icloud.slash", "\(host) is offline", Theme.textMuted)
            case .failed: ("exclamationmark.triangle", "The last run failed", Theme.danger)
            }
        return HStack(spacing: 7) {
            Image(systemName: symbol)
                .font(.system(size: 12.5, weight: .medium))
                .frame(width: Self.rowMarkWidth)
                .accessibilityHidden(true)
            Text(text)
                .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                .lineLimit(1)
                .frame(maxWidth: .infinity, alignment: .leading)
            if notice == .paused {
                Button("Resume") {
                    actions.run {
                        try await model.workspaceData().setBotPaused(botId: bot.id, paused: false)
                    }
                }
                .font(Theme.sans(12, weight: .semibold, relativeTo: .caption))
                .foregroundStyle(Theme.text)
                .buttonStyle(.plain)
                .disabled(actions.busy)
                .accessibilityIdentifier("board-resume")
            }
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("board-notice")
    }

    // MARK: - Needs you card

    private func needsYouCard(
        rows: [BoardNeedRow],
        bot: Bot,
        drawn: Set<WorkspaceBoardCard>
    ) -> some View {
        let isCollapsed = collapsed.contains(.needs)
        let isExpanded = expanded.contains("needs")
        let slice = BoardShortList.slice(
            rows,
            shortLimit: BoardShortList.needsShortLimit,
            expanded: isExpanded,
            isLive: { _ in false })

        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Button {
                    withAnimation(Motion.collapse) {
                        if collapsed.remove(.needs) == nil {
                            collapsed.insert(.needs)
                        }
                    }
                } label: {
                    HStack(spacing: 6) {
                        SidebarCardTitle(
                            title: "Needs you", card: .needs, botId: bot.id, drawn: drawn, shell: shell)
                        Text("\(rows.count)")
                            .font(Theme.sans(11.5, weight: .medium, relativeTo: .caption))
                            .monospacedDigit()
                            .foregroundStyle(Theme.warning)
                        Spacer(minLength: 4)
                    }
                    .frame(height: 32)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("board-needs-header")

                Button {
                    toggle(.botPage(botId: bot.id, page: .needsYou))
                } label: {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .hoverEffect(.highlight)
                .accessibilityLabel("Open Needs you")
                .accessibilityIdentifier("board-needs-open")
            }
            .padding(.leading, 10)
            .padding(.trailing, 6)

            if !isCollapsed {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(slice.visible) { row in
                        needRow(row, bot: bot)
                    }
                    if let label = slice.toggleLabel {
                        SidebarMoreRow(
                            label: label,
                            leadingInset: Self.textColumnInset + 4,
                            identifier: isExpanded ? "board-needs-less" : "board-needs-more"
                        ) {
                            toggleExpanded("needs")
                        }
                    }
                }
                .padding(.bottom, 6)
            }
        }
        .sidebarFocusedCardPlate(card: .needs, botId: bot.id, drawn: drawn, shell: shell)
    }

    /// Aggregated Needs you row with semantic glyph, muted source-Topic title
    /// subtitle, and quiet summary. NO inline approve/decline buttons (`[d-5c0bdddb11]`);
    /// tapping opens detail in Right Panel (or focuses the asking topic chat).
    private func needRow(
        _ row: BoardNeedRow,
        bot: Bot
    ) -> some View {
        let settlingPage = BotPage.settling(row.item)
        let target = settlingPage.map { RightDetailTarget.botPage(botId: bot.id, page: $0) }
        let cornerText: String? =
            if row.waiting {
                BoardNeedRow.waitingForDevice
            } else {
                row.at.map { relativeTime($0) }
            }
        let hasTopicContext = row.topicContext.topicTitle?.isEmpty == false

        return Button {
            if case .chat(let chatId) = row.item {
                if shell.isLeftSidebarDrawer {
                    shell.closeLeftDrawer()
                }
                model.selectWorkspaceTopic(botId: bot.id, chatId: chatId)
            } else if let target {
                toggle(target)
            }
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .center, spacing: Self.rowMarkGap) {
                    NeedGlyph(row: row)
                        .frame(width: Self.rowMarkWidth)
                    SidebarSelectableRowTitle(text: row.title, target: target, shell: shell)
                    if let cornerText {
                        Text(cornerText)
                            .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                if hasTopicContext {
                    TopicSourceTag(context: row.topicContext, fontSize: 11)
                        .padding(.leading, Self.rowMarkWidth + Self.rowMarkGap)
                }
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .sidebarRowSelectionPlate(target: target, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityIdentifier("need-\(row.id)")
    }

    // MARK: - Routines card (standing workspace routines only)

    private func routinesCard(
        bot: Bot,
        data: any WorkspaceData,
        drawn: Set<WorkspaceBoardCard>
    ) -> some View {
        let isCollapsed = collapsed.contains(.routines)
        let isExpanded = expanded.contains("routines")

        return TimelineView(.everyMinute) { context in
            let now = Int64(context.date.timeIntervalSince1970 * 1000)
            let routines = data.standingRoutines(of: bot.id)
            let slice = BoardShortList.slice(
                routines,
                shortLimit: BoardShortList.defaultShortLimit,
                expanded: isExpanded
            ) { routine in
                let state = BoardRoutineState(routine, now: now)
                return state == .running || state == .starting || standingRoutineIsUnread(routine)
            }

            Group {
                if routines.isEmpty {
                    emptyCardRow(
                        title: "Routines",
                        hint: "Add the first",
                        card: .routines,
                        botId: bot.id,
                        drawn: drawn,
                        identifier: "board-routines-empty"
                    ) {
                        toggle(.botPage(botId: bot.id, page: .routineForm(routineId: nil)))
                    }
                } else {
                    VStack(alignment: .leading, spacing: 2) {
                        cardHeader(
                            title: "Routines",
                            card: .routines,
                            botId: bot.id,
                            drawn: drawn,
                            isCollapsed: isCollapsed,
                            identifier: "board-routines-header"
                        ) {
                            Button {
                                toggle(.botPage(botId: bot.id, page: .routineForm(routineId: nil)))
                            } label: {
                                Image(systemName: "plus")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Theme.textMuted)
                                    .frame(width: 24, height: 24)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .hoverEffect(.highlight)
                            .accessibilityLabel("New routine")
                            .accessibilityIdentifier("board-new-routine")
                        }

                        if !isCollapsed {
                            VStack(alignment: .leading, spacing: 2) {
                                ForEach(slice.visible) { routine in
                                    routineRow(routine, bot: bot, now: now)
                                }
                                if let label = slice.toggleLabel {
                                    SidebarMoreRow(
                                        label: label,
                                        leadingInset: Self.textColumnInset + 4,
                                        identifier: isExpanded ? "board-routines-less" : "board-routines-more"
                                    ) {
                                        toggleExpanded("routines")
                                    }
                                }
                            }
                            .padding(.bottom, 6)
                        }
                    }
                }
            }
            .sidebarFocusedCardPlate(card: .routines, botId: bot.id, drawn: drawn, shell: shell)
        }
    }

    private func routineRow(
        _ routine: BotRoutine,
        bot: Bot,
        now: Int64
    ) -> some View {
        let state = BoardRoutineState(routine, now: now)
        let unread = standingRoutineIsUnread(routine)
        let target = RightDetailTarget.botPage(botId: bot.id, page: .routine(routine.id))
        let note =
            if state == .running, let run = routine.lastRun {
                BotTime.span(now - run.at)
            } else {
                state.note(now: now)
            }

        return Button {
            toggle(target)
            if unread {
                Task { try? await model.markBotRoutineSeen(routineId: routine.id) }
            }
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                RoutineMark(routine: routine, state: state)
                    .frame(width: Self.rowMarkWidth)
                SidebarSelectableRowTitle(
                    text: singleLine(routine.name),
                    target: target,
                    shell: shell,
                    emphasize: unread)
                if unread {
                    UnreadDot()
                }
                Text(note)
                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .opacity(state.dim ? 0.55 : 1)
            .sidebarRowSelectionPlate(target: target, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .contextMenu {
            Button("Run now", systemImage: "play") {
                actions.run { try await model.workspaceData().runRoutine(routineId: routine.id) }
            }
            .disabled(state.runBusy)
            Button("Discuss in new topic", systemImage: "plus.bubble") {
                actions.run {
                    _ = try await model.openWorkspaceTopic(botId: bot.id, fromRoutineId: routine.id)
                    shell.closeLeftDrawer()
                }
            }
            Button("Edit", systemImage: "pencil") {
                shell.openRightDetail(.botPage(botId: bot.id, page: .routineForm(routineId: routine.id)))
            }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) {
                deletingRoutine = routine
            }
        }
        .accessibilityIdentifier("board-routine-\(routine.id)")
    }

    // MARK: - Projects card

    private func projectsCard(
        projects: [BoardProjectLoad],
        bot: Bot,
        drawn: Set<WorkspaceBoardCard>
    ) -> some View {
        let isCollapsed = collapsed.contains(.projects)

        return VStack(alignment: .leading, spacing: 2) {
            cardHeader(
                title: "Projects",
                card: .projects,
                botId: bot.id,
                drawn: drawn,
                isCollapsed: isCollapsed,
                identifier: "board-projects-header"
            ) {
                EmptyView()
            }

            if !isCollapsed {
                LazyVStack(alignment: .leading, spacing: 2) {
                    ForEach(projects) { load in
                        projectBlock(load, bot: bot)
                    }
                }
                .padding(.bottom, 6)
            }
        }
        .sidebarFocusedCardPlate(card: .projects, botId: bot.id, drawn: drawn, shell: shell)
    }

    @ViewBuilder
    private func projectBlock(
        _ load: BoardProjectLoad,
        bot: Bot
    ) -> some View {
        let space = load.space
        let projectTarget = RightDetailTarget.botPage(botId: bot.id, page: .project(space.id))
        let sessions = ProjectLoads.workspaceSessions(botId: bot.id, chats: model.allChats, spaceId: space.id)
        let key = "project-\(space.id)"
        let isExpanded = expanded.contains(key)
        let slice = BoardShortList.slice(
            sessions,
            shortLimit: BoardShortList.defaultShortLimit,
            expanded: isExpanded
        ) { chat in
            let ind = model.indicator(for: chat)
            return ind == .working || ind == .awaitingInput
        }

        Button {
            toggle(projectTarget)
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                LineIconView(.folder, size: 13, color: Theme.textMuted)
                    .frame(width: Self.rowMarkWidth)
                Text(space.displayName)
                    .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .sidebarRowSelectionPlate(target: projectTarget, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityIdentifier("board-project-\(space.id)")

        ForEach(slice.visible) { chat in
            workspaceSessionRow(chat, bot: bot)
        }

        if let label = slice.toggleLabel {
            SidebarMoreRow(
                label: label,
                leadingInset: Self.textColumnInset + 4,
                identifier: isExpanded ? "board-project-\(space.id)-less" : "board-project-\(space.id)-more"
            ) {
                toggleExpanded(key)
            }
        }
    }

    private func workspaceSessionRow(
        _ chat: Chat,
        bot: Bot
    ) -> some View {
        let target = RightDetailTarget.session(chatId: chat.id, botId: bot.id)
        let indicator = model.indicator(for: chat)
        let title = singleLine(plainMarkdown(chat.displayTitle))

        return Button {
            toggle(target)
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                workspaceSessionMark(indicator)
                    .frame(width: Self.rowMarkWidth)
                SidebarSelectableRowTitle(
                    text: title,
                    target: target,
                    shell: shell,
                    unselectedColor: Theme.text.opacity(0.84))
                Text(relativeTime(chat.lastMessageAt ?? chat.createdAt))
                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 5.5)
            .sidebarRowSelectionPlate(target: target, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .contextMenu {
            OpenInNewWindowItem(chatId: chat.id)
            Button("Rename…", systemImage: "pencil") { sessionActions.rename(chat) }
            Button("Archive", systemImage: "archivebox") {
                withAnimation(Motion.resort) { model.archive(chatId: chat.id) }
            }
            Divider()
            Button("Delete…", systemImage: "trash", role: .destructive) { sessionActions.delete(chat) }
        }
        .accessibilityIdentifier("board-session-\(chat.id)")
    }

    @ViewBuilder
    private func workspaceSessionMark(_ indicator: ChatIndicator) -> some View {
        switch indicator {
        case .working:
            ProgressRing(state: .running, size: 12)
        case .awaitingInput:
            Image(systemName: "questionmark.circle")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.warning)
        case .errored:
            Image(systemName: "xmark.circle")
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(Theme.danger)
        // Defense-in-depth: workspace sessions settle to .idle in
        // `chatIndicator`, and never paint a green check on Projects card rows.
        case .completed, .idle:
            Color.clear.frame(width: 1, height: 1)
        }
    }

    // MARK: - Connections card

    private func connectionsCard(
        bot: Bot,
        data: any WorkspaceData,
        drawn: Set<WorkspaceBoardCard>
    ) -> some View {
        let isCollapsed = collapsed.contains(.connections)
        let isExpanded = expanded.contains("connections")
        let connRows = data.boardConnectionRows(bot.id)
        let invites = data.openInvites(of: bot.id)
        let slice = BoardShortList.slice(
            connRows,
            shortLimit: BoardShortList.defaultShortLimit,
            expanded: isExpanded
        ) { row in
            row.standing == .review || row.standing == .answering || row.standing == .asking
        }

        return Group {
            if connRows.isEmpty && invites.isEmpty {
                emptyCardRow(
                    title: "Connections",
                    hint: "Connect a workspace",
                    card: .connections,
                    botId: bot.id,
                    drawn: drawn,
                    identifier: "board-connections"
                ) {
                    toggle(.botPage(botId: bot.id, page: .connect))
                }
            } else {
                VStack(alignment: .leading, spacing: 2) {
                    cardHeader(
                        title: "Connections",
                        card: .connections,
                        botId: bot.id,
                        drawn: drawn,
                        isCollapsed: isCollapsed,
                        identifier: "board-connections-header"
                    ) {
                        Button {
                            toggle(.botPage(botId: bot.id, page: .connect))
                        } label: {
                            Image(systemName: "plus")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Theme.textMuted)
                                .frame(width: 24, height: 24)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .hoverEffect(.highlight)
                        .accessibilityLabel("Connect a workspace")
                        .accessibilityIdentifier("board-connect")
                    }

                    if !isCollapsed {
                        LazyVStack(alignment: .leading, spacing: 2) {
                            ForEach(slice.visible) { row in
                                connectionRow(row, bot: bot)
                            }
                            if let label = slice.toggleLabel {
                                SidebarMoreRow(
                                    label: label,
                                    leadingInset: Self.textColumnInset + 4,
                                    identifier: isExpanded ? "board-connections-less" : "board-connections-more"
                                ) {
                                    toggleExpanded("connections")
                                }
                            }
                            if let soonest = invites.map(\.expiresAt).min() {
                                let inviteTarget = RightDetailTarget.botPage(botId: bot.id, page: .connect)
                                Button {
                                    toggle(inviteTarget)
                                } label: {
                                    HStack(spacing: Self.rowMarkGap) {
                                        Image(systemName: "key")
                                            .font(.system(size: 12, weight: .medium))
                                            .foregroundStyle(Theme.textMuted)
                                            .frame(width: Self.rowMarkWidth)
                                        SidebarSelectableRowTitle(
                                            text: invites.count == 1 ? "Invite open" : "\(invites.count) invites open",
                                            target: inviteTarget,
                                            shell: shell)
                                        Text(inviteLeft(soonest))
                                            .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                                            .foregroundStyle(Theme.textFaint)
                                            .monospacedDigit()
                                            .fixedSize()
                                    }
                                    .padding(.horizontal, Self.rowHorizontalPad)
                                    .padding(.vertical, 6)
                                    .sidebarRowSelectionPlate(target: inviteTarget, shell: shell)
                                }
                                .buttonStyle(.plain)
                                .hoverEffect(.highlight)
                                .padding(.horizontal, 4)
                                .accessibilityIdentifier("board-invites")
                            }
                        }
                        .padding(.bottom, 6)
                    }
                }
            }
        }
        .sidebarFocusedCardPlate(card: .connections, botId: bot.id, drawn: drawn, shell: shell)
    }

    private func connectionRow(
        _ row: BoardConnectionRow,
        bot: Bot
    ) -> some View {
        let connection = row.connection
        let target = RightDetailTarget.botPage(botId: bot.id, page: .connection(connection.id))
        let (who, theirs) = connection.peer.names

        return Button {
            toggle(target)
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                Group {
                    switch row.standing {
                    case .review:
                        BoardGlyph(symbol: reviewSymbol, color: Theme.warning)
                    case .answering, .asking:
                        FlightRing { now in
                            (model.data?.exchanges(of: connection.botId, connectionId: connection.id) ?? [])
                                .contains { $0.moving(now: now) }
                        }
                    default:
                        PeerAvatar(peer: connection.peer, size: 15)
                    }
                }
                .frame(width: Self.rowMarkWidth)

                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    SidebarSelectableRowTitle(text: who, target: target, shell: shell, fillWidth: false)
                        .layoutPriority(1)
                    if let theirs {
                        Text("· \(theirs)")
                            .font(Theme.sans(12, relativeTo: .caption))
                            .foregroundStyle(Theme.textMuted)
                    }
                }
                .lineLimit(1)
                .frame(maxWidth: .infinity, alignment: .leading)

                if let note = connection.note(row.standing) {
                    Text(note)
                        .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                        .fixedSize()
                }
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .opacity([.off, .leaving].contains(row.standing) ? 0.55 : 1)
            .sidebarRowSelectionPlate(target: target, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityIdentifier("board-connection-\(connection.id)")
    }

    // MARK: - History card (archived Topics + executed Work filter access)

    private func historyCard(
        bot: Bot,
        data: any WorkspaceData,
        archived: [BotSegment],
        drawn: Set<WorkspaceBoardCard>
    ) -> some View {
        let isCollapsed = collapsed.contains(.history)
        let isExpanded = expanded.contains("history")
        let slice = BoardShortList.slice(
            archived,
            shortLimit: BoardShortList.defaultShortLimit,
            expanded: isExpanded,
            isLive: { _ in false })

        return VStack(alignment: .leading, spacing: 2) {
            cardHeader(
                title: "History",
                card: .history,
                botId: bot.id,
                drawn: drawn,
                isCollapsed: isCollapsed,
                identifier: "board-history-header"
            ) {
                Button {
                    toggle(.history(botId: bot.id))
                } label: {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Theme.textMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .hoverEffect(.highlight)
                .accessibilityLabel("Search history and work")
                .accessibilityIdentifier("board-history-search")
            }

            if !isCollapsed {
                LazyVStack(alignment: .leading, spacing: 2) {
                    if archived.isEmpty {
                        Button {
                            toggle(.history(botId: bot.id))
                        } label: {
                            HStack(spacing: Self.rowMarkGap) {
                                Image(systemName: "clock.arrow.trianglehead.counterclockwise.rotate.90")
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(Theme.textFaint)
                                    .frame(width: Self.rowMarkWidth)
                                Text("Topics & work archive")
                                    .font(Theme.sans(12, relativeTo: .caption))
                                    .foregroundStyle(Theme.textMuted)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .padding(.horizontal, Self.rowHorizontalPad)
                            .padding(.vertical, 5)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .padding(.horizontal, 4)
                    } else {
                        let workCounts = Self.executedWorkCountsByChat(works: data.botRecords.work)
                        let now = nowMs()
                        ForEach(slice.visible) { segment in
                            archivedTopicRow(
                                segment,
                                bot: bot,
                                workCount: workCounts[segment.chatId] ?? 0,
                                now: now)
                        }
                        if let label = slice.toggleLabel {
                            SidebarMoreRow(
                                label: label,
                                leadingInset: Self.textColumnInset + 4,
                                identifier: isExpanded ? "board-history-less" : "board-history-more"
                            ) {
                                toggleExpanded("history")
                            }
                        }
                    }
                }
                .padding(.bottom, 6)
            }
        }
        .sidebarFocusedCardPlate(card: .history, botId: bot.id, drawn: drawn, shell: shell)
    }

    static func executedWorkCountsByChat(works: [BotWork]) -> [String: Int] {
        var counts: [String: Int] = [:]
        for work in works where work.state != .cancelled {
            counts[work.chatId, default: 0] += 1
        }
        return counts
    }

    private func archivedTopicRow(
        _ segment: BotSegment,
        bot: Bot,
        workCount: Int,
        now: Int64
    ) -> some View {
        let target = RightDetailTarget.botPage(botId: bot.id, page: .topic(segment.id, entryId: nil))
        let dateLabel = TopicDates.card(at: segment.closedAt ?? segment.lastAt ?? segment.openedAt, now: now)

        return Button {
            toggle(target)
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .center, spacing: Self.rowMarkGap) {
                    Image(systemName: "archivebox")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(Theme.textFaint)
                        .frame(width: Self.rowMarkWidth)
                    SidebarSelectableRowTitle(
                        text: singleLine(segment.cardTitle),
                        target: target,
                        shell: shell,
                        unselectedColor: Theme.text.opacity(0.82))
                    if !dateLabel.isEmpty {
                        Text(dateLabel)
                            .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                if workCount > 0 {
                    Text(workCount == 1 ? "1 executed work" : "\(workCount) executed works")
                        .font(Theme.sans(10.5, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .padding(.leading, Self.rowMarkWidth + Self.rowMarkGap)
                }
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 5.5)
            .sidebarRowSelectionPlate(target: target, shell: shell)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityIdentifier("board-history-topic-\(segment.id)")
    }

    // MARK: - Card header & empty state

    /// Single-line empty card header matching desktop `schedule.rs` ("Routines  Add the first")
    /// and `network.rs` ("Connections  Connect a workspace").
    private func emptyCardRow(
        title: String,
        hint: String,
        card: WorkspaceBoardCard,
        botId: String,
        drawn: Set<WorkspaceBoardCard>,
        identifier: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 7) {
                SidebarCardTitle(title: title, card: card, botId: botId, drawn: drawn, shell: shell)
                Text(hint)
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.textMuted.opacity(0.6))
                    .lineLimit(1)
                Spacer(minLength: 4)
            }
            .padding(.horizontal, 10)
            .frame(height: 32)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityIdentifier(identifier)
    }

    private func cardHeader<Accessory: View>(
        title: String,
        card: WorkspaceBoardCard,
        botId: String,
        drawn: Set<WorkspaceBoardCard>,
        isCollapsed: Bool,
        canCollapse: Bool = true,
        identifier: String,
        @ViewBuilder accessory: () -> Accessory
    ) -> some View {
        HStack(spacing: 6) {
            Button {
                guard canCollapse else { return }
                withAnimation(Motion.collapse) {
                    if collapsed.remove(card) == nil {
                        collapsed.insert(card)
                    }
                }
            } label: {
                HStack(spacing: 5) {
                    SidebarCardTitle(title: title, card: card, botId: botId, drawn: drawn, shell: shell)
                    if canCollapse, isCollapsed {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(Theme.textFaint)
                    }
                    Spacer(minLength: 4)
                }
                .frame(height: 32)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier(identifier)

            accessory()
        }
        .padding(.leading, 10)
        .padding(.trailing, 6)
    }

    private var emptyWorkspacesState: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("No workspaces yet")
                .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                .foregroundStyle(Theme.text)
            Text("A workspace looks after the projects you give it: it answers, plans and runs work.")
                .font(Theme.sans(12, relativeTo: .caption))
                .foregroundStyle(Theme.textMuted)
                .fixedSize(horizontal: false, vertical: true)
            Button("New Workspace", action: onNewWorkspace)
                .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
                .buttonStyle(.glass)
                .disabled(model.devices.isEmpty)
                .padding(.top, 4)
                .accessibilityIdentifier("board-empty-new-workspace")
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .sidebarCardPlate(isFocused: true)
        .padding(10)
        .frame(maxHeight: .infinity, alignment: .top)
    }

    // MARK: - Helpers

    private func toggle(_ target: RightDetailTarget) {
        shell.toggleRightDetail(target)
    }

    private func toggleExpanded(_ key: String) {
        withAnimation(Motion.fadeQuick) {
            if expanded.contains(key) {
                expanded.remove(key)
            } else {
                expanded.insert(key)
            }
        }
    }
}

// MARK: - Isolated Active Topics card & leaf focus modifiers

/// Leaf modifier observing `model.focusedTopicChatId(for: bot) == chatId` so
/// switching between open parallel topics animates ONLY the affected topic
/// rows' highlight plates without invalidating `WorkspaceSidebarBoard` or even
/// `SidebarTopicsCard` when open topic count is within `openTopicsSoftCap`.
private struct SidebarTopicRowFocusPlate: ViewModifier {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let chatId: String

    func body(content: Content) -> some View {
        let isFocused = model.focusedTopicChatId(for: bot) == chatId
        content
            .background(
                isFocused ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .motionAnimation(Motion.fadeQuick, value: isFocused)
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            .accessibilityAddTraits(isFocused ? .isSelected : [])
    }
}

/// Leaf topic title isolating focus-weight/color observation from the topic list.
private struct SidebarTopicRowTitle: View {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let chatId: String
    let title: String
    let isUnread: Bool

    var body: some View {
        let isFocused = model.focusedTopicChatId(for: bot) == chatId
        Text(title)
            .font(Theme.sans(12.5, weight: isFocused ? .semibold : .regular, relativeTo: .footnote))
            .foregroundStyle(isFocused || isUnread ? Theme.text : Theme.text.opacity(0.86))
            .lineLimit(1)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Leaf leading status mark isolating focus observation from the topic list.
private struct SidebarTopicLeadingMark: View {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let chatId: String
    let status: TopicStatus
    let indicator: ChatIndicator

    var body: some View {
        let isFocused = model.focusedTopicChatId(for: bot) == chatId
        TopicLeadingMark(status: status, indicator: indicator, isFocused: isFocused)
    }
}

/// Isolated Active Topics section for `WorkspaceSidebarBoard`. Keeps
/// `model.focusedTopicChatByBot` completely out of `WorkspaceSidebarBoard.body`
/// (and out of this card's body too whenever open count <= `openTopicsSoftCap`)
/// so tapping a topic never re-evaluates Needs you, Routines, Projects,
/// Connections, History, or Shortcuts.
private struct SidebarTopicsCard: View {
    @Environment(AppModel.self) private var model
    let bot: Bot
    let data: any WorkspaceData
    let tree: ChatTree
    let drawn: Set<WorkspaceBoardCard>
    let shell: TabletShellController
    let isCollapsed: Bool
    let actionsBusy: Bool
    let onToggleCollapsed: () -> Void
    let onNewTopic: () -> Void
    let onArchiveTopic: (String) -> Void
    let onToggleRightDetail: (RightDetailTarget) -> Void

    private static let rowMarkWidth: CGFloat = 15
    private static let rowMarkGap: CGFloat = 8
    private static let rowHorizontalPad: CGFloat = 8

    var body: some View {
        let allOpen = model.visibleAllOpenTopics(of: bot.id)
        // `openTopics` only consults `primaryChat` when capping above
        // `openTopicsSoftCap`; skipping that read at or below the cap keeps
        // even this card's body out of topic-switch invalidations.
        let primaryForCap: String? =
            allOpen.count > openTopicsSoftCap ? model.focusedTopicChatId(for: bot) : nil
        let topics = model.visibleOpenTopics(of: bot, primaryChat: primaryForCap, tree: tree)
        let softCapHint: String? = model.topicSoftCapNoticeByBot[bot.id]

        // Legacy workspaces without `botSegments` rows still surface their primary chat
        // unless that topic is currently being optimistically archived.
        let displayedTopics: [BotSegment] =
            topics.isEmpty
            ? (model.isTopicArchiving(bot.chatId)
                ? []
                : [
                    BotSegment(
                        id: bot.chatId, botId: bot.id, chatId: bot.chatId, seq: 1, state: .open, reason: .first,
                        openedAt: bot.createdAt, title: data.botChat(bot)?.displayTitle ?? bot.name)
                ])
            : topics

        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Button(action: onToggleCollapsed) {
                    HStack(spacing: 5) {
                        SidebarCardTitle(title: "Topics", card: .topics, botId: bot.id, drawn: drawn, shell: shell)
                        if isCollapsed {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(Theme.textFaint)
                        }
                        Spacer(minLength: 4)
                    }
                    .frame(height: 32)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("board-topics-header")

                Button(action: onNewTopic) {
                    Image(systemName: "plus")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.textMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .hoverEffect(.highlight)
                .disabled(actionsBusy)
                .accessibilityLabel("New topic")
                .accessibilityIdentifier("board-new-topic")
            }
            .padding(.leading, 10)
            .padding(.trailing, 6)

            if !isCollapsed {
                TimelineView(.everyMinute) { context in
                    let now = Int64(context.date.timeIntervalSince1970 * 1000)
                    VStack(alignment: .leading, spacing: 2) {
                        if let softCapHint {
                            Text(softCapHint)
                                .font(Theme.sans(11, relativeTo: .caption2))
                                .foregroundStyle(Theme.textFaint)
                                .lineLimit(2)
                                .padding(.horizontal, 12)
                                .padding(.bottom, 4)
                                .accessibilityIdentifier("board-topics-cap-hint")
                        }
                        ForEach(displayedTopics) { segment in
                            let activity = data.topicActivity(for: segment.chatId, tree: tree, now: now)
                            let indicator = data.chat(id: segment.chatId).map { model.indicator(for: $0) } ?? .idle
                            let children = data.topicSpineChildren(of: segment.chatId, tree: tree, now: now)
                            topicRowWithSpine(
                                segment: segment,
                                activity: activity,
                                indicator: indicator,
                                children: children,
                                canArchive: !topics.isEmpty,
                                now: now)
                        }
                    }
                    .padding(.bottom, 6)
                    .animation(Motion.fadeQuick, value: displayedTopics.map(\.chatId))
                }
            }
        }
        .sidebarFocusedCardPlate(card: .topics, botId: bot.id, drawn: drawn, shell: shell)
        .onChange(of: data.historyVersion) { _, _ in
            model.pruneSettledArchivingTopics()
        }
    }

    private func selectTopic(_ chatId: String) {
        if shell.isLeftSidebarDrawer {
            shell.closeLeftDrawer()
        }
        model.selectWorkspaceTopic(botId: bot.id, chatId: chatId)
    }

    @ViewBuilder
    private func topicRowWithSpine(
        segment: BotSegment,
        activity: TopicActivity,
        indicator: ChatIndicator,
        children: [TopicSpineChild],
        canArchive: Bool,
        now: Int64
    ) -> some View {
        let wtLabel = worktreeChipLabel(segment.worktreePath)
        let cornerTime: String? =
            activity.status == .idle
            ? relativeTime(activity.lastActivityAt > 0 ? activity.lastActivityAt : (segment.lastAt ?? segment.openedAt))
            : nil

        VStack(alignment: .leading, spacing: 1) {
            Button {
                selectTopic(segment.chatId)
            } label: {
                VStack(alignment: .leading, spacing: 3) {
                    HStack(alignment: .center, spacing: Self.rowMarkGap) {
                        SidebarTopicLeadingMark(
                            bot: bot, chatId: segment.chatId, status: activity.status, indicator: indicator
                        )
                        .frame(width: Self.rowMarkWidth)
                        SidebarTopicRowTitle(
                            bot: bot, chatId: segment.chatId, title: singleLine(segment.cardTitle),
                            isUnread: activity.status == .unread)
                        if let cornerTime {
                            Text(cornerTime)
                                .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                                .foregroundStyle(Theme.textFaint)
                                .monospacedDigit()
                                .fixedSize()
                        }
                    }
                    if let wtLabel {
                        TopicWorktreeChip(label: wtLabel)
                            .padding(.leading, Self.rowMarkWidth + Self.rowMarkGap)
                    }
                }
                .padding(.horizontal, Self.rowHorizontalPad)
                .padding(.vertical, 6)
                .modifier(SidebarTopicRowFocusPlate(bot: bot, chatId: segment.chatId))
            }
            .buttonStyle(.plain)
            .hoverEffect(.highlight)
            .padding(.horizontal, 4)
            .contextMenu {
                Button("Focus topic", systemImage: "bubble.left") {
                    selectTopic(segment.chatId)
                }
                if canArchive {
                    Divider()
                    Button("Archive topic", systemImage: "archivebox") {
                        onArchiveTopic(segment.chatId)
                    }
                }
            }
            .accessibilityIdentifier("board-topic-\(segment.chatId)")

            // Strictly shallow 2-level vertical hairline spine for live/unread
            // `Work` and live topic-scoped `Routine` children only.
            if !children.isEmpty {
                HStack(alignment: .top, spacing: 0) {
                    Rectangle()
                        .fill(Theme.border.opacity(0.65))
                        .frame(width: 1)
                        .padding(.vertical, 4)
                    VStack(alignment: .leading, spacing: 1) {
                        ForEach(children, id: \.listId) { child in
                            spineChildRow(child: child, now: now)
                        }
                    }
                    .padding(.leading, 8)
                }
                .padding(.leading, 19)
                .padding(.trailing, 4)
                .padding(.bottom, 2)
            }
        }
    }

    /// Tapping a 2-level spine child opens Right Detail Panel WITHOUT switching
    /// the focused center Topic, and dispatches seen state for unread items.
    private func spineChildRow(child: TopicSpineChild, now: Int64) -> some View {
        let target: RightDetailTarget =
            switch child.kind {
            case .work: .botPage(botId: bot.id, page: .workItem(child.id))
            case .routine: .botPage(botId: bot.id, page: .routine(child.id))
            }
        let work = child.kind == .work ? data.work(id: child.id) : nil
        let routine = child.kind == .routine ? data.routine(id: child.id) : nil
        let showRoutineUnread = child.kind == .routine && child.status == .unread
        let note: String? =
            switch child.kind {
            case .work:
                work.flatMap {
                    spineWorkCorner(work: $0, status: child.status, now: now) { ts, _ in relativeTime(ts) }
                }
            case .routine:
                if let routine {
                    switch child.status {
                    case .running:
                        routine.lastRun.map { BotTime.span(now - $0.at) }
                    case .awaitingInput:
                        nil
                    case .unread, .idle, .waiting:
                        if case .next(let at) = BoardRoutineState(routine, now: now) {
                            BotTime.next(at, now: now)
                        } else {
                            nil
                        }
                    }
                } else {
                    nil
                }
            }

        return Button {
            onToggleRightDetail(target)
            switch child.kind {
            case .work:
                if work?.isUnread == true {
                    Task { try? await model.markBotWorkSeen(workId: child.id) }
                }
            case .routine:
                if routine?.hasUnreadRun == true {
                    Task { try? await model.markBotRoutineSeen(routineId: child.id) }
                }
            }
        } label: {
            HStack(alignment: .center, spacing: 6) {
                SpineChildMark(child: child, work: work, routine: routine)
                    .frame(width: 14)
                SidebarSelectableRowTitle(
                    text: singleLine(child.title),
                    target: target,
                    shell: shell,
                    size: 12,
                    relativeTo: .caption,
                    emphasize: showRoutineUnread,
                    unselectedColor: Theme.textMuted)
                if showRoutineUnread {
                    UnreadDot()
                }
                if let note {
                    Text(note)
                        .font(Theme.sans(10, weight: .medium, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                        .fixedSize()
                }
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 5)
            .sidebarRowSelectionPlate(target: target, shell: shell, cornerRadius: 7)
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityIdentifier("board-spine-\(child.kind.rawValue)-\(child.id)")
    }
}

// MARK: - Pinned Shortcuts footer

/// Pinned bottom footer in `WorkspaceSidebarBoard` displaying wrapping neutral
/// shortcut chips (`shortcuts.rs`), reusing `{input}` prompting, long-press
/// reorder/delete, and brief checkmark send feedback.
private struct SidebarShortcutsFooter: View {
    let shortcuts: [BotShortcut]
    let send: (String) -> Bool
    let reorder: ([String]) -> Void
    let delete: (BotShortcut) -> Void

    @State private var asking: BotShortcut?
    @State private var sent: String?
    @State private var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Shortcuts")
                .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
                .foregroundStyle(Theme.text)
                .padding(.horizontal, 4)

            WrappingFlowLayout(horizontalSpacing: 6, verticalSpacing: 6) {
                ForEach(shortcuts) { shortcut in
                    chip(shortcut)
                }
            }

            if let failure {
                Text(failure)
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 4)
                    .onTapGesture { self.failure = nil }
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 8)
        .padding(.bottom, 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .modifier(ShortcutSendConfirmation(pending: $asking, send: fire))
        .accessibilityIdentifier("workspace-shortcuts")
    }

    private func chip(_ shortcut: BotShortcut) -> some View {
        let ids = shortcuts.map(\.id)
        let done = sent == shortcut.id

        return Button {
            asking = shortcut
        } label: {
            HStack(spacing: 5) {
                Image(systemName: done ? "checkmark" : BotStyle.shortcutSymbol(shortcut.icon))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(done ? Theme.success : Theme.textMuted)
                    .contentTransition(.symbolEffect(.replace))
                Text(shortcut.label)
                    .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                    .foregroundStyle(Theme.text.opacity(0.9))
                    .lineLimit(1)
            }
            .padding(.horizontal, 9)
            .frame(height: 26)
            .background(Theme.groupedRow.opacity(0.76), in: Capsule())
            .overlay(Capsule().strokeBorder(Theme.border.opacity(0.45), lineWidth: 0.5))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .contextMenu {
            if let left = WorkspaceChatText.moved(ids, shortcut.id, by: -1) {
                Button("Move Left", systemImage: "arrow.left") { reorder(left) }
            }
            if let right = WorkspaceChatText.moved(ids, shortcut.id, by: 1) {
                Button("Move Right", systemImage: "arrow.right") { reorder(right) }
            }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) { delete(shortcut) }
        }
        .accessibilityHint("Shows the request for confirmation before sending")
        .accessibilityIdentifier("shortcut-\(shortcut.id)")
    }

    private func fire(_ shortcut: BotShortcut, request: String) {
        guard send(request) else {
            failure = "Couldn't send \(shortcut.label). Please retry."
            return
        }
        failure = nil
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        withAnimation(Motion.fadeQuick) { sent = shortcut.id }
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.6))
            if sent == shortcut.id {
                withAnimation(Motion.fadeQuick) { sent = nil }
            }
        }
    }
}
