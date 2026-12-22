// A workspace chat's history search (docs/design/workspace-segments.md
// §8.3): the toolbar's magnifier opens it; the host searches every topic
// (`SearchWorkspaceHistory`) and the hits come grouped by topic, best first,
// the matched words in bold. A tap closes the search and lands the timeline
// on the hit: the current topic scrolls, an earlier one opens. With the host
// offline it says so and filters the topics' titles and summaries here.

import SwiftUI

struct HistorySearchView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    let bot: Bot
    /// Close handler when hosted in the tablet Right Detail Panel; nil dismisses a sheet.
    var onClose: (() -> Void)? = nil
    /// A chosen hit (or topic), for the presenter to land on.
    let jump: (TopicJump) -> Void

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
                        symbol: "magnifyingglass",
                        closeIdentifier: onClose != nil ? "right-panel-close" : "history-close",
                        onClose: {
                            if let onClose { onClose() } else { dismiss() }
                        })
                    panelSearchField
                    List {
                        content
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
            } else {
                NavigationStack {
                    List {
                        content
                    }
                    .listStyle(.insetGrouped)
                    .scrollContentBackground(.hidden)
                    .background(Theme.surface.ignoresSafeArea())
                    .containerBackground(Theme.surface, for: .navigation)
                    .navigationTitle("History")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .topBarTrailing) {
                            Button("Close", systemImage: "xmark") {
                                if let onClose { onClose() } else { dismiss() }
                            }
                            .accessibilityIdentifier(onClose != nil ? "right-panel-close" : "history-close")
                        }
                    }
                    .searchable(
                        text: $query, placement: .navigationBarDrawer(displayMode: .always),
                        prompt: "Search this workspace's history"
                    )
                    .task(id: query) { await search() }
                }
            }
        }
        .accessibilityIdentifier("history-search")
    }

    private var panelSearchField: some View {
        HStack(spacing: 7) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.textFaint)
            TextField("Search this workspace's history", text: $query)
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
        .padding(.bottom, 4)
    }

    private var segments: [BotSegment] { model.botRecords.segments }

    @ViewBuilder private var content: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            Text("Searches every topic of this chat, the earlier ones too.")
                .font(Theme.sans(13))
                .foregroundStyle(Theme.textMuted)
        } else if let failure {
            Section {
                ForEach(TopicHitGroup.localMatches(segments, botId: bot.id, query: trimmed)) { segment in
                    Button {
                        choose(
                            TopicJump(
                                segmentId: segment.id, chatId: segment.chatId,
                                entryId: segment.range?.from ?? "", segments: segments,
                                currentChatId: bot.chatId))
                    } label: {
                        Text(segment.cardTitle).foregroundStyle(Theme.text)
                    }
                }
            } header: {
                Text(failure)
            }
        } else if let reply {
            let groups = TopicHitGroup.group(reply.hits, segments: segments, currentChatId: bot.chatId)
            if groups.isEmpty, !searching {
                ContentUnavailableView.search(text: trimmed)
            }
            ForEach(groups) { group in
                Section {
                    ForEach(Array(group.hits.enumerated()), id: \.offset) { _, hit in
                        Button {
                            choose(TopicJump(hit: hit, segments: segments, currentChatId: bot.chatId))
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

    private func choose(_ target: TopicJump) {
        if onClose == nil {
            dismiss()
        }
        jump(target)
    }

    private func search() async {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        failure = nil
        guard !trimmed.isEmpty else {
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
