// Desktop-parity Workspace Mode left sidebar for tablet/Duo tiers
// (`crates/ui/src/shell/bots/board.rs` & `shortcuts.rs`): displays the active
// workspace's live cards directly in the left sidebar (Needs you, Work,
// Routines, Projects + workspace-started sessions, Connections, and a compact
// utility strip) with in-place `N more` / `Show less` expansion, a subtle
// neutral elevated plate on the card owning the open right-panel item, and a
// pinned wrapping Shortcuts footer.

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
                        .fill(Theme.groupedRow)
                        .overlay(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .strokeBorder(Theme.border, lineWidth: 0.5)
                        )
                        .shadow(color: Color.black.opacity(0.05), radius: 3, x: 0, y: 1)
                }
            }
    }
}

extension View {
    func sidebarCardPlate(isFocused: Bool) -> some View {
        modifier(SidebarCardPlate(isFocused: isFocused))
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
        .sessionActionPrompts(sessionActions) { deleted in
            if case .session(let chatId, _) = shell.rightDetailTarget, chatId == deleted.id {
                shell.closeRightDetail()
            }
        }
    }

    private func boardContent(bot: Bot, data: any WorkspaceData) -> some View {
        let notice = data.boardNotice(bot)
        let needRows = data.boardNeedRows(bot)
        let workItems = data.work(of: bot.id)
        let projects = data.boardProjects(bot)
        let shortcuts = data.shortcuts(of: bot.id)

        var drawn = Set<WorkspaceBoardCard>([.routines, .connections, .utility])
        if !needRows.isEmpty { drawn.insert(.needs) }
        if !workItems.isEmpty { drawn.insert(.work) }
        if !projects.isEmpty { drawn.insert(.projects) }

        let activeTarget = shell.isRightPanelOpen ? shell.rightDetailTarget : nil
        let wanted =
            activeTarget?.botId == bot.id
            ? WorkspaceBoardCard.cardOf(activeTarget) { chatId in model.chat(id: chatId)?.botThread }
            : nil
        let focusedCard = WorkspaceBoardCard.focusedCard(wanted: wanted, drawn: drawn)

        return VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if let notice {
                        noticeBanner(notice, bot: bot)
                    }
                    if !needRows.isEmpty {
                        needsYouCard(
                            rows: needRows,
                            bot: bot,
                            activeTarget: activeTarget,
                            isFocused: focusedCard == .needs)
                    }
                    if !workItems.isEmpty {
                        workCard(
                            items: workItems,
                            bot: bot,
                            activeTarget: activeTarget,
                            isFocused: focusedCard == .work)
                    }
                    routinesCard(
                        bot: bot,
                        data: data,
                        activeTarget: activeTarget,
                        isFocused: focusedCard == .routines)
                    if !projects.isEmpty {
                        projectsCard(
                            projects: projects,
                            bot: bot,
                            activeTarget: activeTarget,
                            isFocused: focusedCard == .projects)
                    }
                    connectionsCard(
                        bot: bot,
                        data: data,
                        activeTarget: activeTarget,
                        isFocused: focusedCard == .connections)
                    utilityStrip(
                        bot: bot,
                        activeTarget: activeTarget,
                        isFocused: focusedCard == .utility)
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
        activeTarget: RightDetailTarget?,
        isFocused: Bool
    ) -> some View {
        let isExpanded = expanded.contains("needs")
        let slice = BoardShortList.slice(
            rows,
            shortLimit: BoardShortList.needsShortLimit,
            expanded: isExpanded,
            isLive: { _ in false })

        return VStack(alignment: .leading, spacing: 2) {
            Button {
                toggle(.botPage(botId: bot.id, page: .needsYou))
            } label: {
                HStack(spacing: 6) {
                    Text("Needs you")
                        .font(Theme.sans(12.5, weight: isFocused ? .semibold : .medium, relativeTo: .footnote))
                        .foregroundStyle(Theme.text)
                    Text("\(rows.count)")
                        .font(Theme.sans(11.5, weight: .semibold, relativeTo: .caption))
                        .monospacedDigit()
                        .foregroundStyle(Theme.warning)
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                }
                .padding(.horizontal, 10)
                .frame(height: 32)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .hoverEffect(.highlight)
            .accessibilityIdentifier("board-needs-header")

            VStack(alignment: .leading, spacing: 2) {
                ForEach(slice.visible) { row in
                    needRow(row, bot: bot, activeTarget: activeTarget)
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
        .sidebarCardPlate(isFocused: isFocused)
    }

    private func needRow(
        _ row: BoardNeedRow,
        bot: Bot,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let settlingPage = BotPage.settling(row.item) ?? .needsYou
        let target = RightDetailTarget.botPage(botId: bot.id, page: settlingPage)
        let isSelected = activeTarget == target
        let inlineDecisions = needDecisions(for: row)

        return HStack(alignment: .center, spacing: 6) {
            Button {
                toggle(target)
            } label: {
                HStack(alignment: .center, spacing: Self.rowMarkGap) {
                    NeedGlyph(row: row)
                        .frame(width: Self.rowMarkWidth)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(row.title)
                            .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                            .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.88))
                            .lineLimit(inlineDecisions.isEmpty ? 1 : 2)
                            .multilineTextAlignment(.leading)
                        if row.waiting {
                            Text(BoardNeedRow.waitingForDevice)
                                .font(Theme.sans(10.5, relativeTo: .caption2))
                                .foregroundStyle(Theme.textFaint)
                                .lineLimit(1)
                        } else if !inlineDecisions.isEmpty, !row.sub.isEmpty {
                            Text(row.sub)
                                .font(Theme.sans(10.5, relativeTo: .caption2))
                                .foregroundStyle(Theme.textMuted)
                                .lineLimit(1)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    if inlineDecisions.isEmpty, let at = row.at {
                        Text(relativeTime(at))
                            .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if !inlineDecisions.isEmpty {
                HStack(spacing: 4) {
                    ForEach(inlineDecisions, id: \.identifier) { decision in
                        Button {
                            actions.run(decision.perform)
                        } label: {
                            Image(systemName: decision.symbol)
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(decision.isDestructive ? Theme.danger : Theme.bg)
                                .frame(width: 24, height: 24)
                                .background(
                                    decision.isDestructive ? Theme.text.opacity(0.06) : Theme.text,
                                    in: Circle()
                                )
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .disabled(actions.busy)
                        .accessibilityLabel(decision.title)
                        .accessibilityIdentifier(decision.identifier)
                    }
                }
            }
        }
        .padding(.horizontal, Self.rowHorizontalPad)
        .padding(.vertical, 6)
        .background(
            isSelected ? Theme.text.opacity(0.08) : Color.clear,
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
        .padding(.horizontal, 4)
        .hoverEffect(.highlight)
        .contextMenu {
            ForEach(inlineDecisions, id: \.identifier) { decision in
                Button(
                    decision.title,
                    systemImage: decision.symbol,
                    role: decision.isDestructive ? .destructive : nil
                ) {
                    actions.run(decision.perform)
                }
            }
        }
        .accessibilityIdentifier("need-\(row.id)")
    }

    private struct InlineNeedDecision {
        let title: String
        let symbol: String
        let isDestructive: Bool
        let identifier: String
        let perform: @MainActor () async throws -> Void
    }

    private func needDecisions(for row: BoardNeedRow) -> [InlineNeedDecision] {
        switch row.item {
        case .approval(let id):
            return [
                InlineNeedDecision(
                    title: "Decline",
                    symbol: "xmark",
                    isDestructive: true,
                    identifier: "row-decline-\(row.id)"
                ) {
                    try await model.workspaceData().resolveApproval(approvalId: id, approve: false)
                },
                InlineNeedDecision(
                    title: "Approve",
                    symbol: "checkmark",
                    isDestructive: false,
                    identifier: "row-approve-\(row.id)"
                ) {
                    try await model.workspaceData().resolveApproval(approvalId: id, approve: true)
                },
            ]
        case .plan(let id):
            return [
                InlineNeedDecision(
                    title: "Reject",
                    symbol: "xmark",
                    isDestructive: true,
                    identifier: "row-decline-\(row.id)"
                ) {
                    try await model.workspaceData().resolvePlan(workId: id, approve: false)
                },
                InlineNeedDecision(
                    title: "Approve",
                    symbol: "checkmark",
                    isDestructive: false,
                    identifier: "row-approve-\(row.id)"
                ) {
                    try await model.workspaceData().resolvePlan(workId: id, approve: true)
                },
            ]
        default:
            return []
        }
    }

    // MARK: - Work card

    private func workCard(
        items: [BotWork],
        bot: Bot,
        activeTarget: RightDetailTarget?,
        isFocused: Bool
    ) -> some View {
        let isCollapsed = collapsed.contains(.work)
        let isExpanded = expanded.contains("work")
        let slice = BoardShortList.slice(
            items,
            shortLimit: BoardShortList.defaultShortLimit,
            expanded: isExpanded,
            isLive: \.isLive)

        return VStack(alignment: .leading, spacing: 2) {
            cardHeader(
                title: "Work",
                card: .work,
                isFocused: isFocused,
                isCollapsed: isCollapsed,
                identifier: "board-work-header"
            ) {
                EmptyView()
            }

            if !isCollapsed {
                TimelineView(.everyMinute) { context in
                    let now = Int64(context.date.timeIntervalSince1970 * 1000)
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(slice.visible) { work in
                            workRow(work, bot: bot, now: now, activeTarget: activeTarget)
                        }
                        if let label = slice.toggleLabel {
                            SidebarMoreRow(
                                label: label,
                                leadingInset: Self.textColumnInset + 4,
                                identifier: isExpanded ? "board-work-less" : "board-work-more"
                            ) {
                                toggleExpanded("work")
                            }
                        }
                    }
                    .padding(.bottom, 6)
                }
            }
        }
        .sidebarCardPlate(isFocused: isFocused)
    }

    private func workRow(
        _ work: BotWork,
        bot: Bot,
        now: Int64,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let target = RightDetailTarget.botPage(botId: bot.id, page: .workItem(work.id))
        let isSelected = activeTarget == target
        let cornerText: String
        let cornerColor: Color
        if work.state == .running {
            cornerText = BotTime.span(now - (work.startedAt ?? work.createdAt))
            cornerColor = Theme.textFaint
        } else if work.phase == .awaiting {
            cornerText = "approve"
            cornerColor = Theme.warning
        } else if work.state == .proposed {
            cornerText = "waiting"
            cornerColor = Theme.textFaint
        } else {
            cornerText = relativeTime(work.endedAt ?? work.createdAt)
            cornerColor = Theme.textFaint
        }

        return Button {
            toggle(target)
        } label: {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .center, spacing: Self.rowMarkGap) {
                    WorkMark(work: work)
                        .frame(width: Self.rowMarkWidth)
                    Text(singleLine(work.title))
                        .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                        .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.86))
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(cornerText)
                        .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                        .foregroundStyle(cornerColor)
                        .monospacedDigit()
                        .fixedSize()
                }
                if work.state == .running {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(work.phase == .stopping ? "Stopping…" : work.currentStepLine)
                            .font(Theme.sans(11, relativeTo: .caption2))
                            .foregroundStyle(Theme.textMuted)
                            .lineLimit(1)
                        if work.steps.count > 1 {
                            workStepProgressBar(work)
                        }
                    }
                    .padding(.leading, Self.rowMarkWidth + Self.rowMarkGap)
                }
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("board-work-\(work.id)")
    }

    private func workStepProgressBar(_ work: BotWork) -> some View {
        let (done, total) = work.progress
        let fraction = total > 0 ? min(max(Double(done) / Double(total), 0), 1) : 0
        return GeometryReader { geo in
            ZStack(alignment: .leading) {
                Capsule()
                    .fill(Theme.text.opacity(0.10))
                if fraction > 0 {
                    Capsule()
                        .fill(work.asking ? Theme.warning : Theme.text.opacity(0.55))
                        .frame(width: max(4, geo.size.width * fraction))
                }
            }
        }
        .frame(height: 2.5)
        .accessibilityLabel("\(done) of \(total) steps done")
    }

    // MARK: - Routines card

    private func routinesCard(
        bot: Bot,
        data: any WorkspaceData,
        activeTarget: RightDetailTarget?,
        isFocused: Bool
    ) -> some View {
        let isCollapsed = collapsed.contains(.routines)
        let isExpanded = expanded.contains("routines")

        return TimelineView(.everyMinute) { context in
            let now = Int64(context.date.timeIntervalSince1970 * 1000)
            let routines = data.routinesInOrder(of: bot.id, now: now)
            let slice = BoardShortList.slice(
                routines,
                shortLimit: BoardShortList.defaultShortLimit,
                expanded: isExpanded
            ) { routine in
                let state = BoardRoutineState(routine, now: now)
                return state == .running || state == .starting
            }

            VStack(alignment: .leading, spacing: 2) {
                cardHeader(
                    title: "Routines",
                    card: .routines,
                    isFocused: isFocused,
                    isCollapsed: isCollapsed,
                    canCollapse: !routines.isEmpty,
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

                if routines.isEmpty {
                    Button {
                        toggle(.botPage(botId: bot.id, page: .routineForm(routineId: nil)))
                    } label: {
                        HStack(spacing: Self.rowMarkGap) {
                            Image(systemName: "clock")
                                .font(.system(size: 12.5, weight: .medium))
                                .foregroundStyle(Theme.textFaint)
                                .frame(width: Self.rowMarkWidth)
                            Text("No routines yet")
                                .font(Theme.sans(12, relativeTo: .caption))
                                .foregroundStyle(Theme.textFaint)
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, Self.rowHorizontalPad)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .padding(.horizontal, 4)
                    .padding(.bottom, 4)
                    .accessibilityIdentifier("board-routines-empty")
                } else if !isCollapsed {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(slice.visible) { routine in
                            routineRow(routine, bot: bot, now: now, activeTarget: activeTarget)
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
            .sidebarCardPlate(isFocused: isFocused)
        }
    }

    private func routineRow(
        _ routine: BotRoutine,
        bot: Bot,
        now: Int64,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let state = BoardRoutineState(routine, now: now)
        let target = RightDetailTarget.botPage(botId: bot.id, page: .routine(routine.id))
        let isSelected = activeTarget == target
        let note =
            if state == .running, let run = routine.lastRun {
                BotTime.span(now - run.at)
            } else {
                state.note(now: now)
            }

        return Button {
            toggle(target)
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                RoutineMark(routine: routine, state: state)
                    .frame(width: Self.rowMarkWidth)
                Text(singleLine(routine.name))
                    .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                    .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.86))
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(note)
                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .opacity(state.dim ? 0.55 : 1)
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .contextMenu {
            Button("Run now", systemImage: "play") {
                actions.run { try await model.workspaceData().runRoutine(routineId: routine.id) }
            }
            .disabled(state.runBusy)
            Button("Edit", systemImage: "pencil") {
                shell.openRightDetail(.botPage(botId: bot.id, page: .routineForm(routineId: routine.id)))
            }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) {
                deletingRoutine = routine
            }
        }
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("board-routine-\(routine.id)")
    }

    // MARK: - Projects card

    private func projectsCard(
        projects: [BoardProjectLoad],
        bot: Bot,
        activeTarget: RightDetailTarget?,
        isFocused: Bool
    ) -> some View {
        let isCollapsed = collapsed.contains(.projects)

        return VStack(alignment: .leading, spacing: 2) {
            cardHeader(
                title: "Projects",
                card: .projects,
                isFocused: isFocused,
                isCollapsed: isCollapsed,
                identifier: "board-projects-header"
            ) {
                EmptyView()
            }

            if !isCollapsed {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(projects) { load in
                        projectBlock(load, bot: bot, activeTarget: activeTarget)
                    }
                }
                .padding(.bottom, 6)
            }
        }
        .sidebarCardPlate(isFocused: isFocused)
    }

    @ViewBuilder
    private func projectBlock(
        _ load: BoardProjectLoad,
        bot: Bot,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let space = load.space
        let projectTarget = RightDetailTarget.botPage(botId: bot.id, page: .project(space.id))
        let projectSelected = activeTarget == projectTarget
        let showRemoteHost = space.deviceId != bot.hostDeviceId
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
                if showRemoteHost {
                    Text(model.deviceName(space.deviceId))
                        .font(Theme.sans(10.5, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 6)
            .background(
                projectSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityAddTraits(projectSelected ? .isSelected : [])
        .accessibilityIdentifier("board-project-\(space.id)")

        ForEach(slice.visible) { chat in
            workspaceSessionRow(chat, bot: bot, activeTarget: activeTarget)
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
        bot: Bot,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let target = RightDetailTarget.session(chatId: chat.id, botId: bot.id)
        let isSelected = activeTarget == target
        let indicator = model.indicator(for: chat)
        let title = singleLine(plainMarkdown(chat.displayTitle))

        return Button {
            toggle(target)
        } label: {
            HStack(alignment: .center, spacing: Self.rowMarkGap) {
                workspaceSessionMark(indicator)
                    .frame(width: Self.rowMarkWidth)
                Text(title)
                    .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                    .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.84))
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(relativeTime(chat.lastMessageAt ?? chat.createdAt))
                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.horizontal, Self.rowHorizontalPad)
            .padding(.vertical, 5.5)
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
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
        .accessibilityAddTraits(isSelected ? .isSelected : [])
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
        case .completed:
            Image(systemName: "checkmark")
                .font(.system(size: 10.5, weight: .bold))
                .foregroundStyle(Theme.success)
        case .errored:
            Image(systemName: "xmark.circle")
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(Theme.danger)
        case .idle:
            Color.clear.frame(width: 1, height: 1)
        }
    }

    // MARK: - Connections card

    private func connectionsCard(
        bot: Bot,
        data: any WorkspaceData,
        activeTarget: RightDetailTarget?,
        isFocused: Bool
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

        return VStack(alignment: .leading, spacing: 2) {
            cardHeader(
                title: "Connections",
                card: .connections,
                isFocused: isFocused,
                isCollapsed: isCollapsed,
                canCollapse: !connRows.isEmpty || !invites.isEmpty,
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

            if connRows.isEmpty && invites.isEmpty {
                Button {
                    toggle(.botPage(botId: bot.id, page: .connect))
                } label: {
                    HStack(spacing: Self.rowMarkGap) {
                        Image(systemName: "person.2")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.textFaint)
                            .frame(width: Self.rowMarkWidth)
                        Text("Connect a workspace")
                            .font(Theme.sans(12, relativeTo: .caption))
                            .foregroundStyle(Theme.textFaint)
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, Self.rowHorizontalPad)
                    .padding(.vertical, 6)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.horizontal, 4)
                .padding(.bottom, 4)
                .accessibilityIdentifier("board-connections")
            } else if !isCollapsed {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(slice.visible) { row in
                        connectionRow(row, bot: bot, activeTarget: activeTarget)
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
                        let inviteSelected = activeTarget == inviteTarget
                        Button {
                            toggle(inviteTarget)
                        } label: {
                            HStack(spacing: Self.rowMarkGap) {
                                Image(systemName: "key")
                                    .font(.system(size: 12, weight: .medium))
                                    .foregroundStyle(Theme.textMuted)
                                    .frame(width: Self.rowMarkWidth)
                                Text(invites.count == 1 ? "Invite open" : "\(invites.count) invites open")
                                    .font(
                                        Theme.sans(
                                            12.5, weight: inviteSelected ? .medium : .regular, relativeTo: .footnote)
                                    )
                                    .foregroundStyle(Theme.text.opacity(0.86))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                Text(inviteLeft(soonest))
                                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                                    .foregroundStyle(Theme.textFaint)
                                    .monospacedDigit()
                                    .fixedSize()
                            }
                            .padding(.horizontal, Self.rowHorizontalPad)
                            .padding(.vertical, 6)
                            .background(
                                inviteSelected ? Theme.text.opacity(0.08) : Color.clear,
                                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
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
        .sidebarCardPlate(isFocused: isFocused)
    }

    private func connectionRow(
        _ row: BoardConnectionRow,
        bot: Bot,
        activeTarget: RightDetailTarget?
    ) -> some View {
        let connection = row.connection
        let target = RightDetailTarget.botPage(botId: bot.id, page: .connection(connection.id))
        let isSelected = activeTarget == target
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
                    Text(who)
                        .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                        .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.86))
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
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("board-connection-\(connection.id)")
    }

    // MARK: - Compact utility strip

    private func utilityStrip(
        bot: Bot,
        activeTarget: RightDetailTarget?,
        isFocused: Bool
    ) -> some View {
        let activityTarget = RightDetailTarget.botPage(botId: bot.id, page: .activity)
        let memoryTarget = RightDetailTarget.botPage(botId: bot.id, page: .memory(.workspace(botId: bot.id)))
        let decisionsTarget = RightDetailTarget.botPage(botId: bot.id, page: .decisions(segmentId: nil))

        let memoryActive: Bool = {
            if case .botPage(let id, .memory) = activeTarget, id == bot.id { return true }
            if case .botPage(let id, .memoryFile) = activeTarget, id == bot.id { return true }
            return false
        }()
        let decisionsActive: Bool = {
            if case .botPage(let id, .decisions) = activeTarget, id == bot.id { return true }
            return false
        }()

        return HStack(spacing: 4) {
            utilityButton(
                title: "Activity",
                symbol: "waveform.path.ecg",
                selected: activeTarget == activityTarget,
                identifier: "board-activity"
            ) {
                toggle(activityTarget)
            }
            utilityButton(
                title: "Memory",
                symbol: "book",
                selected: memoryActive,
                identifier: "board-memory"
            ) {
                toggle(memoryTarget)
            }
            utilityButton(
                title: "Decisions",
                symbol: "flag",
                selected: decisionsActive,
                identifier: "board-decisions"
            ) {
                toggle(decisionsTarget)
            }
        }
        .padding(4)
        .sidebarCardPlate(isFocused: isFocused)
    }

    private func utilityButton(
        title: String,
        symbol: String,
        selected: Bool,
        identifier: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: symbol)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(selected ? Theme.text : Theme.textMuted)
                Text(title)
                    .font(Theme.sans(11.5, weight: selected ? .semibold : .medium, relativeTo: .caption))
                    .foregroundStyle(selected ? Theme.text : Theme.textMuted)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 6)
            .padding(.horizontal, 6)
            .background(
                selected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier(identifier)
    }

    // MARK: - Card header & empty state

    private func cardHeader<Accessory: View>(
        title: String,
        card: WorkspaceBoardCard,
        isFocused: Bool,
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
                    Text(title)
                        .font(Theme.sans(12.5, weight: isFocused ? .semibold : .medium, relativeTo: .footnote))
                        .foregroundStyle(Theme.text)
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
        withAnimation(Motion.resize) {
            shell.toggleRightDetail(target)
        }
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
    @State private var input = ""
    @State private var sent: String?
    @State private var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Shortcuts")
                .font(Theme.sans(11.5, weight: .medium, relativeTo: .caption))
                .foregroundStyle(Theme.textMuted)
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
        .alert(
            asking?.label ?? "Shortcut",
            isPresented: Binding(get: { asking != nil }, set: { if !$0 { asking = nil } }),
            presenting: asking
        ) { shortcut in
            TextField("Optional text", text: $input)
            Button("Cancel", role: .cancel) {}
            Button("Send") { fire(shortcut, input: input) }
                .disabled(shortcut.request(with: input).isEmpty)
        } message: { shortcut in
            Text(clip(shortcut.request, max: 160))
        }
        .accessibilityIdentifier("workspace-shortcuts")
    }

    private func chip(_ shortcut: BotShortcut) -> some View {
        let ids = shortcuts.map(\.id)
        let done = sent == shortcut.id

        return Button {
            if shortcut.wantsInput {
                input = ""
                asking = shortcut
            } else {
                fire(shortcut, input: "")
            }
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
        .accessibilityHint(shortcut.wantsInput ? "Asks for optional text, then sends" : "Sends this request")
        .accessibilityIdentifier("shortcut-\(shortcut.id)")
    }

    private func fire(_ shortcut: BotShortcut, input: String) {
        let request = shortcut.wantsInput ? shortcut.request(with: input) : shortcut.request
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
