// Compact iPhone & Folded iPhone Duo workspace board sheet (`BotOverviewPage`):
// dual-tab layout splitting the two-zone Parallel Topics hierarchy so compact
// screens avoid an overly long combined scroll:
// - `话题线` (Upper Zone): aggregated Needs you (semantic glyph + muted source-
//   Topic title, NO inline approve/decline buttons) + open Topics (restrained
//   in-place leading status mark, worktree chip, swipe-to-archive) + shallow
//   2-level child spine (live/unread Work & topic-scoped Routines).
// - `工作区底座` (Lower Zone): standing Routines (subtle neutral unread dot),
//   Projects, Connections, Shortcuts, History (archived Topics w/ executed Work
//   + Work filter), Decisions, Activity, and Memory.

import SwiftUI

/// Compact phone workspace board sheet tabs.
enum WorkspaceBoardTab: String, CaseIterable, Identifiable {
    case topics
    case base

    var id: Self { self }

    var title: String {
        switch self {
        case .topics: "话题线"
        case .base: "工作区底座"
        }
    }
}

struct BotOverviewPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let botId: String
    @State private var selectedTab: WorkspaceBoardTab = .topics
    @State private var actions = BotActionRunner()
    @State private var askingShortcut: BotShortcut?
    @State private var shortcutInput = ""
    @State private var confirmNewTopic = false

    /// Routines it lists before "All routines".
    static let routineRows = 5
    /// Connections it lists before "All connections".
    static let connectionRows = 5
    /// Archived topics listed before opening full History.
    static let historyRows = 4

    var body: some View {
        if let data = model.data, let bot = data.bot(id: botId) {
            content(data, bot)
        } else {
            ContentUnavailableView(
                "No Workspace", systemImage: "questionmark.square.dashed",
                description: Text("It may have been deleted on another device."))
        }
    }

    private func content(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        List {
            header(data, bot)
            switch selectedTab {
            case .topics:
                needsYou(data, bot)
                activeTopics(data, bot)
            case .base:
                standingRoutinesSection(data, bot)
                projects(data, bot)
                connections(data)
                shortcutsSection(data, bot)
                historySection(data, bot)
                Section {
                    NavigationLink(value: BotPage.decisions(segmentId: nil)) {
                        BoardRow(title: "Decisions") { BoardGlyph(symbol: "checkmark.seal") }
                    }
                    .accessibilityIdentifier("board-decisions")
                    NavigationLink(value: BotPage.activity) {
                        BoardRow(title: "Activity") { BoardGlyph(symbol: "waveform.path.ecg") }
                    }
                    .accessibilityIdentifier("board-activity")
                    NavigationLink(value: BotPage.memory(.workspace(botId: bot.id))) {
                        BoardRow(title: "Memory") { BoardGlyph(symbol: "book") }
                    }
                    .accessibilityIdentifier("board-memory")
                }
                .groupedRowStyle()
            }
        }
        .botPageStyleWithTopAccessory(title: bot.name) {
            tabBar
        }
        // The header block names the workspace; the bar stays quiet.
        .toolbar {
            ToolbarItem(placement: .principal) { Text("") }
        }
        .alert(
            askingShortcut?.label ?? "Shortcut",
            isPresented: Binding(get: { askingShortcut != nil }, set: { if !$0 { askingShortcut = nil } }),
            presenting: askingShortcut
        ) { shortcut in
            TextField("Optional text", text: $shortcutInput)
            Button("Cancel", role: .cancel) {}
            Button("Send") {
                let text = shortcut.request(with: shortcutInput)
                if model.sendWorkspaceShortcutRequest(text, bot: bot) {
                    dismiss()
                }
            }
            .disabled(shortcut.request(with: shortcutInput).isEmpty)
        } message: { shortcut in
            Text(clip(shortcut.request, max: 160))
        }
        .confirmationDialog(
            "Start a new topic?",
            isPresented: $confirmNewTopic,
            titleVisibility: .visible
        ) {
            Button("New Topic") {
                actions.run {
                    _ = try await model.openWorkspaceTopic(botId: bot.id)
                    dismiss()
                }
            }
        } message: {
            Text("Open a new parallel topic in this workspace.")
        }
        .botActionAlert(actions)
    }

    private var tabBar: some View {
        Picker("Workspace section", selection: $selectedTab) {
            ForEach(WorkspaceBoardTab.allCases) { tab in
                Text(tab.title).tag(tab)
            }
        }
        .pickerStyle(.segmented)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(Theme.surface)
        .accessibilityIdentifier("board-tab-picker")
    }

    // MARK: Header

    private func header(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        Section {
            HStack(spacing: 14) {
                BotAvatar(bot: bot, size: 48)
                VStack(alignment: .leading, spacing: 3) {
                    Text(bot.name)
                        .font(Theme.sans(20, weight: .semibold, relativeTo: .title3))
                        .foregroundStyle(Theme.text)
                        .lineLimit(2)
                        .accessibilityAddTraits(.isHeader)
                    Text(data.accessSummary(of: bot))
                        .font(Theme.sans(13, relativeTo: .subheadline))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(2)
                }
                Spacer(minLength: 0)
            }
            .padding(.vertical, 2)
            if let notice = data.boardNotice(bot) {
                noticeRow(notice, bot: bot)
            }
        }
        .groupedRowStyle()
    }

    /// Something off, in one line; a pause offers Resume in place.
    private func noticeRow(_ notice: BoardNotice, bot: Bot) -> some View {
        let (symbol, text, tint): (String, String, Color) =
            switch notice {
            case .paused: ("pause.circle", "\(bot.name) is paused", Theme.warning)
            case .offline(let host): ("icloud.slash", "\(host) is offline", Theme.textMuted)
            case .failed: ("exclamationmark.triangle", "The last run failed", Theme.danger)
            }
        return HStack(spacing: 10) {
            Image(systemName: symbol)
                .font(.system(size: 14, weight: .medium))
                .frame(width: 18)
                .accessibilityHidden(true)
            Text(text)
                .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                .frame(maxWidth: .infinity, alignment: .leading)
            if notice == .paused {
                Button("Resume") {
                    actions.run { try await model.workspaceData().setBotPaused(botId: bot.id, paused: false) }
                }
                .buttonStyle(.glass)
                .disabled(actions.busy)
                .accessibilityIdentifier("board-resume")
            }
        }
        .foregroundStyle(tint)
    }

    // MARK: Upper Zone (`话题线`) — Needs you

    @ViewBuilder
    private func needsYou(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let rows = data.boardNeedRows(bot)
        if !rows.isEmpty {
            Section {
                ForEach(rows) { row in
                    quietNeedLink(row, bot: bot)
                }
            } header: {
                NavigationLink(value: BotPage.needsYou) {
                    ListSectionHeader(title: "Needs you") {
                        Text("\(rows.count)")
                            .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                            .foregroundStyle(Theme.warning)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("board-needs-header")
            }
            .groupedRowStyle()
        }
    }

    /// Quiet aggregated Needs you row: source-topic dot + title + summary;
    /// NO inline approve/decline buttons (`[d-5c0bdddb11]`).
    @ViewBuilder
    private func quietNeedLink(_ row: BoardNeedRow, bot: Bot) -> some View {
        if let page = BotPage.settling(row.item) {
            NavigationLink(value: page) {
                NeedRowView(row: row, titleLines: 2)
            }
            .accessibilityIdentifier("need-\(row.id)")
        } else {
            Button {
                if case .chat(let chatId) = row.item {
                    model.selectWorkspaceTopic(botId: bot.id, chatId: chatId)
                    dismiss()
                }
            } label: {
                NeedRowView(row: row, titleLines: 2)
            }
            .tint(Theme.text)
            .accessibilityIdentifier("need-\(row.id)")
        }
    }

    // MARK: Upper Zone (`话题线`) — Open Topics + shallow 2-level child spine

    private func activeTopics(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let focusedChatId = model.focusedTopicChatId(for: bot)
        let topics = data.openTopics(of: bot, primaryChat: focusedChatId)
        let softCapHint: String? = model.topicSoftCapNoticeByBot[bot.id]
        let displayedTopics: [BotSegment] =
            topics.isEmpty
            ? [
                BotSegment(
                    id: bot.chatId, botId: bot.id, chatId: bot.chatId, seq: 1, state: .open, reason: .first,
                    openedAt: bot.createdAt, title: data.botChat(bot)?.displayTitle ?? bot.name)
            ]
            : topics
        let tree = data.chatTree
        let now = nowMs()

        return Section {
            if let softCapHint {
                Text(softCapHint)
                    .font(Theme.sans(12.5, relativeTo: .footnote))
                    .foregroundStyle(Theme.textFaint)
                    .accessibilityIdentifier("board-topics-cap-hint")
            }
            ForEach(displayedTopics) { segment in
                let activity = data.topicActivity(for: segment.chatId, tree: tree, now: now)
                let indicator = data.chat(id: segment.chatId).map { model.indicator(for: $0) } ?? .idle
                let children = data.topicSpineChildren(of: segment.chatId, tree: tree, now: now)
                let isFocused = segment.chatId == focusedChatId

                Button {
                    model.selectWorkspaceTopic(botId: bot.id, chatId: segment.chatId)
                    dismiss()
                } label: {
                    topicRowLabel(segment: segment, activity: activity, indicator: indicator, isFocused: isFocused)
                }
                .tint(Theme.text)
                .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                    if !topics.isEmpty {
                        Button("Archive", systemImage: "archivebox") {
                            actions.run {
                                _ = try await model.archiveWorkspaceTopic(botId: bot.id, chatId: segment.chatId)
                            }
                        }
                        .tint(Theme.textMuted)
                    }
                }
                .accessibilityIdentifier("board-topic-\(segment.chatId)")

                ForEach(children, id: \.listId) { child in
                    compactSpineChildRow(child: child, data: data, now: now)
                }
            }
        } header: {
            ListSectionHeader(title: "Topics") {
                Button {
                    confirmNewTopic = true
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.textMuted)
                        .frame(minWidth: 32, minHeight: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(actions.busy)
                .accessibilityLabel("New topic")
                .accessibilityIdentifier("board-new-topic")
            }
        }
        .groupedRowStyle()
    }

    private func topicRowLabel(
        segment: BotSegment,
        activity: TopicActivity,
        indicator: ChatIndicator,
        isFocused: Bool
    ) -> some View {
        let wtLabel = worktreeChipLabel(segment.worktreePath)
        return HStack(alignment: .center, spacing: 10) {
            TopicLeadingMark(status: activity.status, indicator: indicator, isFocused: isFocused)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(singleLine(segment.cardTitle))
                        .font(Theme.sans(16, weight: isFocused ? .semibold : .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    if isFocused {
                        Text("Current")
                            .font(Theme.sans(11, weight: .medium, relativeTo: .caption2))
                            .foregroundStyle(Theme.textMuted)
                    }
                }
                if let wtLabel {
                    TopicWorktreeChip(label: wtLabel)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if activity.status == .idle {
                Text(BotTime.ago(segment.lastAt ?? segment.openedAt))
                    .font(Theme.sans(13, relativeTo: .subheadline))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
            }
        }
        .padding(.vertical, 2)
    }

    /// Shallow 2-level child row on compact phone: opens detail page WITHOUT
    /// switching the focused center Topic, and dispatches seen state when unread.
    private func compactSpineChildRow(
        child: TopicSpineChild,
        data: any WorkspaceData,
        now: Int64
    ) -> some View {
        let page: BotPage =
            switch child.kind {
            case .work: .workItem(child.id)
            case .routine: .routine(child.id)
            }
        let work = child.kind == .work ? data.work(id: child.id) : nil
        let routine = child.kind == .routine ? data.routine(id: child.id) : nil
        let showRoutineUnread = child.kind == .routine && child.status == .unread
        let note: String? =
            switch child.kind {
            case .work:
                if let work {
                    switch child.status {
                    case .running:
                        BotTime.span(now - (work.startedAt ?? work.createdAt))
                    case .awaitingInput:
                        BotTime.ago(work.createdAt)
                    case .unread:
                        BotTime.ago(work.endedAt ?? work.createdAt)
                    case .waiting, .idle:
                        nil
                    }
                } else {
                    nil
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

        return NavigationLink(value: page) {
            HStack(alignment: .center, spacing: 8) {
                Rectangle()
                    .fill(Theme.border.opacity(0.65))
                    .frame(width: 1, height: 22)
                    .padding(.leading, 8)
                SpineChildMark(child: child, work: work, routine: routine)
                    .frame(width: 16)
                Text(singleLine(child.title))
                    .font(Theme.sans(14.5, weight: showRoutineUnread ? .medium : .regular, relativeTo: .subheadline))
                    .foregroundStyle(showRoutineUnread ? Theme.text : Theme.textMuted)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if showRoutineUnread {
                    UnreadDot()
                }
                if let note {
                    Text(note)
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                }
            }
            .padding(.vertical, 1)
        }
        .simultaneousGesture(
            TapGesture().onEnded {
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
            }
        )
        .accessibilityIdentifier("board-spine-\(child.kind.rawValue)-\(child.id)")
    }

    // MARK: Lower Zone (`工作区底座`) — Standing Routines

    private func standingRoutinesSection(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let routines = data.standingRoutines(of: bot.id)
        return Section {
            if routines.isEmpty {
                NavigationLink(value: BotPage.routines) {
                    BoardRow(title: "No standing routines yet", sub: "Jobs it runs on a schedule or when you ask.") {
                        BoardGlyph(symbol: "clock")
                    }
                    .opacity(0.7)
                }
            }
            ForEach(routines.prefix(Self.routineRows)) { routine in
                let unread = standingRoutineIsUnread(routine)
                NavigationLink(value: BotPage.routine(routine.id)) {
                    RoutineRow(routine: routine)
                }
                .simultaneousGesture(
                    TapGesture().onEnded {
                        if unread {
                            Task { try? await model.markBotRoutineSeen(routineId: routine.id) }
                        }
                    }
                )
                .accessibilityIdentifier("board-routine-\(routine.id)")
            }
            if routines.count > Self.routineRows {
                NavigationLink(value: BotPage.routines) {
                    BoardRow(title: "All routines", trailing: "\(routines.count)") { BoardGlyph(symbol: "clock") }
                }
            }
        } header: {
            ListSectionHeader(title: "Routines") {
                NavigationLink(value: BotPage.routineForm(routineId: nil)) {
                    Image(systemName: "plus")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.textMuted)
                        .frame(minWidth: 32, minHeight: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("New routine")
                .accessibilityIdentifier("board-new-routine")
            }
        }
        .groupedRowStyle()
    }

    // MARK: Lower Zone (`工作区底座`) — Projects

    @ViewBuilder
    private func projects(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let loads = data.boardProjects(bot)
        if !loads.isEmpty {
            Section {
                ForEach(loads) { load in
                    NavigationLink(value: BotPage.project(load.space.id)) {
                        BoardRow(
                            title: load.space.displayName,
                            sub: projectSub(data, bot, load.space),
                            trailing: load.note,
                            trailingColor: load.asking > 0 ? Theme.warning : Theme.textFaint
                        ) {
                            BoardGlyph(symbol: "folder")
                        }
                    }
                    .accessibilityIdentifier("board-project-\(load.space.id)")
                }
            } header: {
                NavigationLink(value: BotPage.projects) {
                    ListSectionHeader(title: "Projects")
                }
                .buttonStyle(.plain)
            }
            .groupedRowStyle()
        }
    }

    private func projectSub(_ data: any WorkspaceData, _ bot: Bot, _ space: Space) -> String {
        let device = space.deviceId == bot.hostDeviceId ? nil : data.botDeviceName(space.deviceId)
        return [device, data.boardProjectMode(bot, space: space)].compactMap { $0 }.joined(separator: " · ")
    }

    // MARK: Lower Zone (`工作区底座`) — Connections

    private func connections(_ data: any WorkspaceData) -> some View {
        let rows = data.boardConnectionRows(botId)
        let invites = data.openInvites(of: botId)
        return Section {
            ForEach(rows.prefix(Self.connectionRows)) { row in
                NavigationLink(value: BotPage.connection(row.connection.id)) {
                    ConnectionRow(row: row)
                }
                .accessibilityIdentifier("board-connection-\(row.connection.id)")
            }
            if rows.count > Self.connectionRows {
                NavigationLink(value: BotPage.connections) {
                    BoardRow(title: "All connections", trailing: "\(rows.count)") { BoardGlyph(symbol: "person.2") }
                }
            }
            if let soonest = invites.map(\.expiresAt).min() {
                NavigationLink(value: BotPage.connect) {
                    BoardRow(
                        title: invites.count == 1 ? "Invite open" : "\(invites.count) invites open",
                        trailing: inviteLeft(soonest)
                    ) {
                        BoardGlyph(symbol: "key")
                    }
                }
                .accessibilityIdentifier("board-invites")
            }
            if rows.isEmpty && invites.isEmpty {
                NavigationLink(value: BotPage.connect) {
                    BoardRow(title: "Connect a workspace") { BoardGlyph(symbol: "person.2") }
                        .opacity(0.7)
                }
                .accessibilityIdentifier("board-connections")
            }
        } header: {
            ListSectionHeader(title: "Connections") {
                NavigationLink(value: BotPage.connect) {
                    Image(systemName: "plus")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.textMuted)
                        .frame(minWidth: 32, minHeight: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Connect a workspace")
                .accessibilityIdentifier("board-connect")
            }
        }
        .groupedRowStyle()
    }

    // MARK: Lower Zone (`工作区底座`) — Shortcuts

    @ViewBuilder
    private func shortcutsSection(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let shortcuts = data.shortcuts(of: bot.id)
        if !shortcuts.isEmpty {
            Section {
                WrappingFlowLayout(horizontalSpacing: 8, verticalSpacing: 8) {
                    ForEach(shortcuts) { shortcut in
                        Button {
                            if shortcut.wantsInput {
                                shortcutInput = ""
                                askingShortcut = shortcut
                            } else if model.sendWorkspaceShortcutRequest(shortcut.request, bot: bot) {
                                dismiss()
                            }
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: BotStyle.shortcutSymbol(shortcut.icon))
                                    .font(.system(size: 12, weight: .medium))
                                    .foregroundStyle(Theme.textMuted)
                                Text(shortcut.label)
                                    .font(Theme.sans(13, weight: .medium, relativeTo: .footnote))
                                    .foregroundStyle(Theme.text)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Theme.groupedInset, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("board-shortcut-\(shortcut.id)")
                    }
                }
                .padding(.vertical, 4)
            } header: {
                ListSectionHeader(title: "Shortcuts")
            }
            .groupedRowStyle()
        }
    }

    // MARK: Lower Zone (`工作区底座`) — History (archived Topics + Work filter)

    private func historySection(_ data: any WorkspaceData, _ bot: Bot) -> some View {
        let archived = data.archivedTopics(of: bot.id)
        return Section {
            ForEach(archived.prefix(Self.historyRows)) { segment in
                let works = data.executedWorks(in: segment.chatId)
                NavigationLink(value: BotPage.topic(segment.id, entryId: nil)) {
                    BoardRow(
                        title: singleLine(segment.cardTitle),
                        sub: works.isEmpty
                            ? segment.summary.map { singleLine(topicPlainParagraph($0)) }
                            : (works.count == 1 ? "1 executed work" : "\(works.count) executed works"),
                        trailing: TopicDates.card(
                            at: segment.closedAt ?? segment.lastAt ?? segment.openedAt, now: nowMs())
                    ) {
                        BoardGlyph(symbol: "archivebox")
                    }
                }
                .accessibilityIdentifier("board-history-topic-\(segment.id)")
            }
            NavigationLink(value: BotPage.history) {
                BoardRow(
                    title: "History & work archive",
                    trailing: archived.isEmpty ? nil : "\(archived.count)"
                ) {
                    BoardGlyph(symbol: "magnifyingglass")
                }
            }
            .accessibilityIdentifier("board-history")
        } header: {
            ListSectionHeader(title: "History")
        }
        .groupedRowStyle()
    }
}
