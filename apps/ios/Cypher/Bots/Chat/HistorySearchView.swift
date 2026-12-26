// Workspace History (docs/design/workspace-segments.md §8.3 + docs/design/work-v2.md §2.1):
// default `Topics` tab anchors every Topic with its spawned Work deliverables
// nested directly beneath it (strict Topic -> Work hierarchy), paired with a
// secondary global `All Work` cross-topic filter tab carrying parent Topic context.

import SwiftUI

enum WorkspaceHistoryTab: String, CaseIterable, Identifiable {
    case topics = "Topics"
    case work = "All Work"

    var id: Self { self }
}

struct HistorySearchView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    let bot: Bot
    /// Close handler when hosted in the tablet Right Detail Panel; nil dismisses a sheet.
    var onClose: (() -> Void)? = nil
    /// True when pushed inside an existing NavigationStack (compact phone board sheet).
    var embeddedInNavigation = false
    /// Opens a work item directly from the `Work` filter tab.
    var onOpenWork: ((String) -> Void)? = nil
    /// A chosen hit (or topic), for the presenter to land on.
    let jump: (TopicJump) -> Void

    @State private var selectedTab: WorkspaceHistoryTab = .topics
    @State private var query = ""
    @State private var reply: TopicSearchReply?
    @State private var searching = false
    @State private var failure: String?

    var body: some View {
        Group {
            if hostedInGlassPanel {
                VStack(spacing: 0) {
                    RightPanelHeader(
                        title: "History",
                        symbol: "clock.arrow.trianglehead.counterclockwise.rotate.90",
                        closeIdentifier: onClose != nil ? "right-panel-close" : "history-close",
                        onClose: {
                            if let onClose { onClose() } else { dismiss() }
                        })
                    panelSearchField
                    filterPicker
                        .padding(.horizontal, 14)
                        .padding(.vertical, 6)
                    List {
                        tabContent
                            .listRowBackground(Color.clear)
                    }
                    .listStyle(.grouped)
                    .contentMargins(.top, 2, for: .scrollContent)
                    .scrollContentBackground(.hidden)
                    .scrollDismissesKeyboard(.interactively)
                }
                .containerBackground(.clear, for: .navigation)
                .toolbar(.hidden, for: .navigationBar)
                .task(id: query) { await search() }
            } else if embeddedInNavigation {
                phoneListContent
            } else {
                NavigationStack {
                    phoneListContent
                        .toolbar {
                            ToolbarItem(placement: .topBarTrailing) {
                                Button("Close", systemImage: "xmark") {
                                    if let onClose { onClose() } else { dismiss() }
                                }
                                .accessibilityIdentifier(onClose != nil ? "right-panel-close" : "history-close")
                            }
                        }
                }
            }
        }
        .accessibilityIdentifier("history-search")
    }

    private var phoneListContent: some View {
        List {
            tabContent
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(Theme.surface.ignoresSafeArea())
        .containerBackground(Theme.surface, for: .navigation)
        .safeAreaInset(edge: .top, spacing: 0) {
            filterPicker
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .background(Theme.surface)
        }
        .navigationTitle("History")
        .navigationBarTitleDisplayMode(.inline)
        .searchable(
            text: $query, placement: .navigationBarDrawer(displayMode: .always),
            prompt: selectedTab == .topics ? "Search topics and history" : "Filter workspace work"
        )
        .task(id: query) { await search() }
    }

    private var filterPicker: some View {
        Picker("History filter", selection: $selectedTab) {
            ForEach(WorkspaceHistoryTab.allCases) { tab in
                Text(tab.rawValue).tag(tab)
            }
        }
        .pickerStyle(.segmented)
        .accessibilityIdentifier("history-filter-picker")
    }

    private var panelSearchField: some View {
        HStack(spacing: 7) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.textFaint)
            TextField(
                selectedTab == .topics ? "Search topics and history" : "Filter workspace work",
                text: $query
            )
            .font(Theme.sans(13.5))
            .foregroundStyle(Theme.text)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .submitLabel(.search)
            if !query.isEmpty {
                Button {
                    query = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.textFaint)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 34)
        .background(Theme.text.opacity(0.055), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .padding(.horizontal, 14)
        .padding(.top, 10)
        .padding(.bottom, 2)
    }

    private var segments: [BotSegment] { model.botRecords.segments }

    @ViewBuilder private var tabContent: some View {
        switch selectedTab {
        case .topics:
            topicsContent
        case .work:
            workContent
        }
    }

    @ViewBuilder private var topicsContent: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let currentChatId = model.focusedTopicChatId(for: bot)
        let now = nowMs()
        if trimmed.isEmpty {
            let cards = historyTopicCards(
                works: model.botRecords.work,
                segments: segments,
                botId: bot.id
            ) { segment in
                TopicDates.card(at: segment.closedAt ?? segment.lastAt ?? segment.openedAt, now: now)
            }
            if cards.isEmpty {
                Text("Topics and their work deliverables appear here. Search above across every topic.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                Section {
                    ForEach(cards) { card in
                        historyTopicCardRow(card, currentChatId: currentChatId, now: now)
                    }
                } header: {
                    Text("Topics")
                }
            }
        } else if let failure {
            let localTopics = TopicHitGroup.localMatches(segments, botId: bot.id, query: trimmed)
            let workGroups = topicWorkGroups(
                works: model.botRecords.work, segments: segments, botId: bot.id, query: trimmed,
                includeCancelled: false)
            let workByChat = Dictionary(uniqueKeysWithValues: workGroups.map { ($0.topicChatId, $0) })
            let localChats = Set(localTopics.map(\.chatId))
            let extraWorkGroups = workGroups.filter { !localChats.contains($0.topicChatId) }
            Section {
                if localTopics.isEmpty && extraWorkGroups.isEmpty {
                    ContentUnavailableView.search(text: trimmed)
                }
                ForEach(localTopics) { segment in
                    let matchedWorkIds = segment.isRange ? [] : (workByChat[segment.chatId]?.workIds ?? [])
                    VStack(alignment: .leading, spacing: 6) {
                        Button {
                            choose(
                                TopicJump(
                                    segmentId: segment.id, chatId: segment.chatId,
                                    entryId: segment.range?.from ?? "", segments: segments,
                                    currentChatId: currentChatId))
                        } label: {
                            Text(singleLine(segment.cardTitle))
                                .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                                .foregroundStyle(Theme.text)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .tint(Theme.text)
                        if !matchedWorkIds.isEmpty {
                            nestedWorkRows(matchedWorkIds, now: now)
                        }
                    }
                    .padding(.vertical, 2)
                }
                ForEach(extraWorkGroups, id: \.topicChatId) { group in
                    searchWorkGroupBlock(group, currentChatId: currentChatId, now: now)
                }
            } header: {
                Text(failure)
            }
        } else if let reply {
            let groups = TopicHitGroup.group(reply.hits, segments: segments, currentChatId: currentChatId)
            let workGroups = topicWorkGroups(
                works: model.botRecords.work, segments: segments, botId: bot.id, query: trimmed,
                includeCancelled: false)
            let workByChat = Dictionary(uniqueKeysWithValues: workGroups.map { ($0.topicChatId, $0) })
            let hitChats = Set(groups.compactMap { $0.hits.first?.chatId })
            let extraWorkGroups = workGroups.filter { !hitChats.contains($0.topicChatId) }
            if groups.isEmpty, extraWorkGroups.isEmpty, !searching {
                ContentUnavailableView.search(text: trimmed)
            }
            ForEach(groups) { group in
                let groupChatId = group.hits.first?.chatId
                let matchedWorkIds = groupChatId.flatMap { workByChat[$0]?.workIds } ?? []
                Section {
                    ForEach(Array(group.hits.enumerated()), id: \.offset) { _, hit in
                        Button {
                            choose(TopicJump(hit: hit, segments: segments, currentChatId: currentChatId))
                        } label: {
                            HistoryHitRow(hit: hit)
                        }
                        .accessibilityIdentifier("history-hit-\(hit.entryId)")
                    }
                    if !matchedWorkIds.isEmpty {
                        nestedWorkRows(matchedWorkIds, now: now)
                            .padding(.vertical, 2)
                    }
                } header: {
                    HStack(alignment: .firstTextBaseline) {
                        Text(group.title)
                        Spacer()
                        if let when = group.when { Text(when) }
                    }
                }
            }
            ForEach(extraWorkGroups, id: \.topicChatId) { group in
                Section {
                    nestedWorkRows(group.workIds, now: now)
                        .padding(.vertical, 2)
                } header: {
                    HStack(spacing: 6) {
                        if let colourIndex = group.topicColourIndex {
                            TopicColourDot(colourIndex: colourIndex, size: 7)
                        }
                        Text(group.topicTitle.map(singleLine) ?? "Earlier topic")
                        Spacer()
                        if group.topicOpen { Text("Open") }
                    }
                }
            }
            let missing = reply.unstored + reply.notIndexed
            if missing > 0 {
                Text(missing == 1 ? "1 topic isn't searchable yet." : "\(missing) topics aren't searchable yet.")
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textFaint)
            }
        } else if searching {
            HStack(spacing: 8) {
                ProgressView()
                Text("Searching…").foregroundStyle(Theme.textMuted)
            }
        }
    }

    private func historyTopicCardRow(
        _ card: HistoryTopicCard,
        currentChatId: String,
        now: Int64
    ) -> some View {
        let segment = card.segmentId.flatMap { id in segments.first { $0.id == id } }
        let summary = segment?.summary?.trimmingCharacters(in: .whitespacesAndNewlines)
        return VStack(alignment: .leading, spacing: 6) {
            Button {
                openTopicCard(card, segment: segment, currentChatId: currentChatId)
            } label: {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .center, spacing: 8) {
                        if let colourIndex = card.topicColourIndex {
                            TopicColourDot(colourIndex: colourIndex, size: 8)
                        } else {
                            Image(systemName: card.topicOpen ? "bubble.left" : "archivebox")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(Theme.textFaint)
                                .accessibilityHidden(true)
                        }
                        Text(card.title)
                            .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                            .foregroundStyle(Theme.text)
                            .lineLimit(2)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if !card.when.isEmpty {
                            Text(card.when)
                                .font(Theme.sans(12, relativeTo: .caption))
                                .foregroundStyle(Theme.textFaint)
                                .monospacedDigit()
                                .fixedSize()
                        }
                    }
                    if let summary, !summary.isEmpty {
                        Text(singleLine(topicPlainParagraph(summary)))
                            .font(Theme.sans(13, relativeTo: .subheadline))
                            .foregroundStyle(Theme.textMuted)
                            .lineLimit(2)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("history-archived-\(card.segmentId ?? card.topicChatId)")

            if !card.workIds.isEmpty {
                nestedWorkRows(card.workIds, now: now)
            }
        }
        .padding(.vertical, 3)
    }

    private func searchWorkGroupBlock(
        _ group: TopicWorkGroup,
        currentChatId: String,
        now: Int64
    ) -> some View {
        let segment = group.segmentId.flatMap { id in segments.first { $0.id == id } }
        let title = group.topicTitle.map(singleLine).flatMap { $0.isEmpty ? nil : $0 } ?? "Earlier topic"
        return VStack(alignment: .leading, spacing: 6) {
            Button {
                let card = HistoryTopicCard(
                    topicChatId: group.topicChatId,
                    segmentId: group.segmentId,
                    title: title,
                    topicOpen: group.topicOpen,
                    topicColourIndex: group.topicColourIndex,
                    when: group.topicOpen ? "Open" : "",
                    workIds: group.workIds,
                    sortAt: group.latestWorkAt,
                    seq: segment?.seq ?? 0)
                openTopicCard(card, segment: segment, currentChatId: currentChatId)
            } label: {
                HStack(spacing: 8) {
                    if let colourIndex = group.topicColourIndex {
                        TopicColourDot(colourIndex: colourIndex, size: 8)
                    } else {
                        Image(systemName: group.topicOpen ? "bubble.left" : "archivebox")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.textFaint)
                    }
                    Text(title)
                        .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if group.topicOpen {
                        Text("Open")
                            .font(Theme.sans(12, relativeTo: .caption))
                            .foregroundStyle(Theme.textFaint)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            nestedWorkRows(group.workIds, now: now)
        }
        .padding(.vertical, 2)
    }

    /// Strict Topic -> Work child rows nested beneath a Topic in History.
    private func nestedWorkRows(_ workIds: [String], now: Int64) -> some View {
        let works = workIds.compactMap { model.data?.work(id: $0) }
        return HStack(alignment: .top, spacing: 0) {
            Rectangle()
                .fill(Theme.border.opacity(0.65))
                .frame(width: 1)
                .padding(.vertical, 2)
            VStack(alignment: .leading, spacing: 4) {
                ForEach(works) { work in
                    nestedWorkRow(work, now: now)
                }
            }
            .padding(.leading, 10)
        }
        .padding(.leading, 4)
    }

    @ViewBuilder
    private func nestedWorkRow(_ work: BotWork, now: Int64) -> some View {
        let cue = workKindCue(work)
        let age = BotTime.ago(work.activityAt, now: now)
        let label = HStack(alignment: .center, spacing: 8) {
            HistoryWorkGlyph(work: work)
                .frame(width: 16)
            VStack(alignment: .leading, spacing: 1) {
                Text(singleLine(work.title))
                    .font(Theme.sans(13.5, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Text("\(cue) · \(age)")
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.textMuted)
                    .monospacedDigit()
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            NoticeChevron()
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())

        if let onOpenWork {
            Button {
                onOpenWork(work.id)
            } label: {
                label
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("history-topic-work-\(work.id)")
        } else {
            NavigationLink(value: BotPage.workItem(work.id)) {
                label
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("history-topic-work-\(work.id)")
        }
    }

    private func openTopicCard(_ card: HistoryTopicCard, segment: BotSegment?, currentChatId: String) {
        if card.topicOpen {
            model.selectWorkspaceTopic(botId: bot.id, chatId: card.topicChatId)
            choose(
                TopicJump(
                    segmentId: card.segmentId ?? card.topicChatId,
                    chatId: card.topicChatId,
                    entryId: "",
                    segments: segments,
                    currentChatId: card.topicChatId))
        } else if let segment {
            choose(
                TopicJump(
                    segmentId: segment.id,
                    chatId: segment.chatId,
                    entryId: segment.range?.from ?? "",
                    segments: segments,
                    currentChatId: currentChatId))
        } else {
            choose(
                TopicJump(
                    segmentId: card.segmentId ?? card.topicChatId,
                    chatId: card.topicChatId,
                    entryId: "",
                    segments: segments,
                    currentChatId: currentChatId))
        }
    }

    @ViewBuilder private var workContent: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let entries = model.data?.allWorkEntries(of: bot.id, query: trimmed, includeCancelled: false) ?? []
        let now = nowMs()
        if entries.isEmpty {
            if trimmed.isEmpty {
                Text("Delegated and orchestrated work across every topic appears here.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                ContentUnavailableView.search(text: query)
            }
        } else {
            Section {
                ForEach(entries) { entry in
                    if let work = model.data?.work(id: entry.workId) {
                        allWorkRow(entry: entry, work: work, now: now)
                    }
                }
            } header: {
                Text("All Work")
            }
        }
    }

    @ViewBuilder
    private func allWorkRow(entry: WorkHistoryEntry, work: BotWork, now: Int64) -> some View {
        let topicTitle = entry.topicTitle.map(singleLine).flatMap { $0.isEmpty ? nil : $0 } ?? "Earlier topic"
        let cue = workKindCue(work)
        let age = BotTime.ago(entry.activityAt, now: now)
        let row = HStack(alignment: .firstTextBaseline, spacing: BoardRowMetrics.markGap) {
            HistoryWorkGlyph(work: work)
                .frame(width: BoardRowMetrics.mark)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(singleLine(work.title))
                        .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(age)
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                        .fixedSize()
                }
                HStack(spacing: 5) {
                    if let colourIndex = entry.topicColourIndex {
                        TopicColourDot(colourIndex: colourIndex, size: 7)
                    }
                    Text("\(topicTitle) · \(cue)")
                        .font(Theme.sans(12.5, relativeTo: .footnote))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                }
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())

        if let onOpenWork {
            Button {
                onOpenWork(work.id)
            } label: {
                row
            }
            .tint(Theme.text)
            .accessibilityIdentifier("history-work-\(work.id)")
        } else {
            NavigationLink(value: BotPage.workItem(work.id)) {
                row
            }
            .accessibilityIdentifier("history-work-\(work.id)")
        }
    }

    private func choose(_ target: TopicJump) {
        if onClose == nil && !embeddedInNavigation {
            dismiss()
        }
        jump(target)
    }

    private func search() async {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        failure = nil
        guard !trimmed.isEmpty, selectedTab == .topics else {
            reply = nil
            return
        }
        // Typing rests a moment before the search goes out.
        try? await Task.sleep(for: .milliseconds(300))
        guard !Task.isCancelled else { return }
        searching = true
        defer { searching = false }
        do {
            let found = try await model.workspaceData().searchWorkspaceHistory(bot: bot, query: trimmed, limit: 30)
            guard !Task.isCancelled else { return }
            reply = found
        } catch {
            guard !Task.isCancelled else { return }
            reply = nil
            failure = HistorySearchText.failure(error, host: model.deviceName(bot.hostDeviceId))
        }
    }
}

/// One hit: its excerpt with the matched words in bold, and who said it.
struct HistoryHitRow: View {
    let hit: TopicHit

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(hit.highlighted)
                .font(Theme.sans(14))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(3)
                .frame(maxWidth: .infinity, alignment: .leading)
            Text(hit.role == "user" ? "You" : "Agent")
                .font(Theme.sans(11))
                .foregroundStyle(Theme.textFaint)
        }
    }
}

enum HistorySearchText {
    /// Why the search didn't answer, leading into the local filter.
    static func failure(_ error: Error, host: String) -> String {
        if let relay = error as? RelayError, case .hostOffline = relay {
            return "Search needs \(host) online. Topic titles and summaries:"
        }
        if let relay = error as? RelayError, case .notConnected = relay {
            return "Search needs \(host) online. Topic titles and summaries:"
        }
        return "Search didn't answer (\(error.localizedDescription)). Topic titles and summaries:"
    }
}
