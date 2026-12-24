// Workspace History (docs/design/workspace-segments.md §8.3 + parallel-topics
// two-zone archive): browses and searches archived Topics (with attached
// executed Work counts) alongside a dedicated `Work` filter tab so completed &
// read work stays accessible after collapsing off the Active Topics spine.

import SwiftUI

enum WorkspaceHistoryTab: String, CaseIterable, Identifiable {
    case topics = "Topics"
    case work = "Work"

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
        if trimmed.isEmpty {
            let archived = model.data?.archivedTopics(of: bot.id) ?? []
            if archived.isEmpty {
                Text("Archived topics and past conversations appear here. Search above across every topic.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                Section {
                    ForEach(archived) { segment in
                        archivedTopicRow(segment, currentChatId: currentChatId)
                    }
                } header: {
                    Text("Archived topics")
                }
            }
        } else if let failure {
            Section {
                ForEach(TopicHitGroup.localMatches(segments, botId: bot.id, query: trimmed)) { segment in
                    Button {
                        choose(
                            TopicJump(
                                segmentId: segment.id, chatId: segment.chatId,
                                entryId: segment.range?.from ?? "", segments: segments,
                                currentChatId: currentChatId))
                    } label: {
                        Text(segment.cardTitle).foregroundStyle(Theme.text)
                    }
                }
            } header: {
                Text(failure)
            }
        } else if let reply {
            let groups = TopicHitGroup.group(reply.hits, segments: segments, currentChatId: currentChatId)
            if groups.isEmpty, !searching {
                ContentUnavailableView.search(text: trimmed)
            }
            ForEach(groups) { group in
                Section {
                    ForEach(Array(group.hits.enumerated()), id: \.offset) { _, hit in
                        Button {
                            choose(TopicJump(hit: hit, segments: segments, currentChatId: currentChatId))
                        } label: {
                            HistoryHitRow(hit: hit)
                        }
                        .accessibilityIdentifier("history-hit-\(hit.entryId)")
                    }
                } header: {
                    HStack(alignment: .firstTextBaseline) {
                        Text(group.title)
                        Spacer()
                        if let when = group.when { Text(when) }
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

    private func archivedTopicRow(_ segment: BotSegment, currentChatId: String) -> some View {
        let works = model.data?.executedWorks(in: segment.chatId) ?? []
        let date = TopicDates.card(at: segment.closedAt ?? segment.lastAt ?? segment.openedAt, now: nowMs())
        return Button {
            choose(
                TopicJump(
                    segmentId: segment.id, chatId: segment.chatId,
                    entryId: segment.range?.from ?? "", segments: segments,
                    currentChatId: currentChatId))
        } label: {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(singleLine(segment.cardTitle))
                        .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if !date.isEmpty {
                        Text(date)
                            .font(Theme.sans(12, relativeTo: .caption))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                    }
                }
                if let summary = segment.summary, !summary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Text(singleLine(topicPlainParagraph(summary)))
                        .font(Theme.sans(13, relativeTo: .subheadline))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(2)
                }
                if !works.isEmpty {
                    HStack(spacing: 6) {
                        Image(systemName: "list.bullet.indent")
                            .font(.system(size: 10.5, weight: .medium))
                        Text(
                            works.count == 1
                                ? "1 executed work · \(singleLine(works[0].title))"
                                : "\(works.count) executed works"
                        )
                        .font(Theme.sans(12, relativeTo: .caption))
                        .lineLimit(1)
                    }
                    .foregroundStyle(Theme.textFaint)
                    .padding(.top, 1)
                }
            }
            .padding(.vertical, 2)
        }
        .tint(Theme.text)
        .accessibilityIdentifier("history-archived-\(segment.id)")
    }

    @ViewBuilder private var workContent: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let allWork = model.data?.work(of: bot.id) ?? []
        let filtered =
            trimmed.isEmpty
            ? allWork
            : allWork.filter { work in
                let hay = "\(work.title) \(work.instruction) \(work.summary ?? "") \(work.result ?? "")".lowercased()
                return hay.contains(trimmed)
            }
        let lists = BoardWorkLists(filtered)
        if lists.isEmpty {
            if trimmed.isEmpty {
                Text("Executed plans and work runs appear here.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                ContentUnavailableView.search(text: query)
            }
        } else {
            workSection("Running", lists.running)
            workSection("Proposed", lists.proposed)
            workSection("Finished", lists.finished)
        }
    }

    @ViewBuilder
    private func workSection(_ title: String, _ items: [BotWork]) -> some View {
        if !items.isEmpty {
            Section {
                ForEach(items) { work in
                    let context = model.data?.topicContext(chatId: work.chatId, botId: bot.id)
                    let row = VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 8) {
                            WorkRow(work: work)
                            if work.isUnread {
                                UnreadDot(size: 6)
                            }
                        }
                        if let context,
                            context.topicColourIndex != nil || (context.topicTitle?.isEmpty == false)
                        {
                            TopicSourceTag(context: context, fontSize: 11.5)
                                .padding(.leading, BoardRowMetrics.textInset)
                        }
                    }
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
            } header: {
                Text(title)
            }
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
