// Workspace History (docs/design/workspace-segments.md §8.3 + docs/design/work-v2.md §2.1):
// default `Topics` tab anchors every Topic with its spawned Work deliverables
// nested directly beneath it (strict Topic -> Work hierarchy), paired with a
// secondary global `All Work` cross-topic filter tab carrying parent Topic context.
//
// Scroll smoothness architecture:
// - `WorkspaceData.historySnapshot()` isolates SwiftUI `@Observable` tracking
//   strictly to `historyVersion` (`segments` + `work`), so unrelated `chats`,
//   `sessions`, `botActivity`, `botRoutines`, and `botDecisions` updates cause
//   zero `HistorySearchView.body` invalidations.
// - `TopicPlainSummaryCache` caches bounded 2-line plain-text previews so
//   scroll-in/reuse never runs Markdown flattening or shapes 1,000+ char
//   summaries through CoreText.
// - `HistoryProjectionMemo` pre-indexes `segmentsById` / `worksById` once in
//   O(S + W) per `(botId, historyVersion, tab, query, minuteBucket, zoneId)`
//   and flattens Topic + nested Work hierarchies into uniform-height virtualized
//   `List` rows rendered by `Equatable` leaf views.

import SwiftUI

enum WorkspaceHistoryTab: String, CaseIterable, Identifiable {
    case topics = "Topics"
    case work = "All Work"

    var id: Self { self }
}

// MARK: - Bounded plain-summary preview cache

/// Bounded main-actor cache of flattened, column-bounded 2-line plain-text
/// summary previews for History topic rows, eliminating per-cell Markdown
/// parsing and excessive CoreText glyph shaping during scroll.
@MainActor
final class TopicPlainSummaryCache {
    static let shared = TopicPlainSummaryCache(maxEntries: 512)
    /// Enough columns to exceed 2 lines on every iPhone, iPhone Duo, and iPad
    /// sheet width at every Dynamic Type size while keeping CoreText shaping
    /// tightly bounded even for 1,500+ char Chinese+Markdown summaries.
    static let previewMaxColumns = 320

    private var entries: [String: String] = [:]
    private var order: [String] = []
    private let maxEntries: Int
    /// Count of cache misses computed (tests).
    private(set) var builds = 0
    /// Number of currently cached entries (tests).
    var count: Int { entries.count }

    init(maxEntries: Int = 512) {
        self.maxEntries = max(1, maxEntries)
    }

    func preview(for rawSummary: String?) -> String? {
        guard let trimmed = rawSummary?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        if let hit = entries[trimmed] {
            return hit.isEmpty ? nil : hit
        }
        builds += 1
        let built = topicPlainParagraphPreview(trimmed, maxColumns: Self.previewMaxColumns)
        entries[trimmed] = built
        order.append(trimmed)
        if order.count > maxEntries {
            let evicted = order.removeFirst()
            entries.removeValue(forKey: evicted)
        }
        return built.isEmpty ? nil : built
    }

    func removeAll() {
        entries.removeAll(keepingCapacity: false)
        order.removeAll(keepingCapacity: false)
        builds = 0
    }
}

// MARK: - Flattened Equatable row models & memoized projection

/// Pure value-type display model for a Topic header row in History.
struct HistoryTopicHeaderRowModel: Identifiable, Hashable, Sendable {
    enum Style: Hashable, Sendable {
        /// Standard archived or open topic row in the default browse list.
        case browseCard
        /// Compact title-only local match row in offline search fallback.
        case offlineLocalTopic
        /// Work-group fallback header when a work matched without a topic hit.
        case offlineWorkGroup
    }

    let id: String
    let accessibilityId: String?
    let style: Style
    let topicChatId: String
    let segmentId: String?
    let entryId: String
    let title: String
    let summaryPreview: String?
    let when: String
    let topicOpen: Bool
    let topicColourIndex: Int?
    let selectTopicOnOpen: Bool
    let hasChildren: Bool
}

/// Pure value-type display model for one nested Work child row directly
/// beneath its parent Topic in History.
struct HistoryNestedWorkRowModel: Identifiable, Hashable, Sendable {
    let rowKey: String
    let workId: String
    let title: String
    let subtitle: String
    let glyph: HistoryWorkGlyphState
    let isFirstChild: Bool
    let isLastChild: Bool
    let hideTopSeparator: Bool
    let usesNavigationLink: Bool

    var id: String { rowKey }
}

/// One flattened virtualized `List` row in the `Topics` tab (browse & offline
/// fallback): replaces monolithic `[Topic + N nested works]` cells with
/// small, uniform-height rows connected by a seamless vertical guide rail.
enum HistoryTopicListRow: Identifiable, Hashable, Sendable {
    case topicHeader(HistoryTopicHeaderRowModel)
    case topicWork(HistoryNestedWorkRowModel)

    var id: String {
        switch self {
        case .topicHeader(let row): "topic:\(row.id)"
        case .topicWork(let row): "work:\(row.rowKey)"
        }
    }
}

/// Pure value-type display model for one row in the `All Work` History tab.
struct HistoryAllWorkRowModel: Identifiable, Hashable, Sendable {
    let workId: String
    let title: String
    let age: String
    let subtitle: String
    let topicColourIndex: Int?
    let glyph: HistoryWorkGlyphState
    let usesNavigationLink: Bool

    var id: String { workId }
}

/// Precomputed online search hit group paired with flattened matched works.
struct HistoryOnlineHitGroupModel: Identifiable, Equatable {
    let id: String
    let title: String
    let when: String?
    let hits: [TopicHit]
    let works: [HistoryNestedWorkRowModel]
}

/// Precomputed online search extra work group (topic matched via work only).
struct HistoryOnlineExtraWorkGroupModel: Identifiable, Equatable {
    let id: String
    let title: String
    let topicColourIndex: Int?
    let topicOpen: Bool
    let works: [HistoryNestedWorkRowModel]
}

struct HistoryOnlineSearchProjection: Equatable {
    let groups: [HistoryOnlineHitGroupModel]
    let extraWorkGroups: [HistoryOnlineExtraWorkGroupModel]
    let missingCount: Int
}

/// Memoizes History list projections per `(botId, historyVersion, tab, query,
/// minuteBucket, zoneId)` with O(S + W) pre-indexed lookups and cached plain
/// summary previews.
@MainActor
final class HistoryProjectionMemo {
    private struct BrowseKey: Hashable {
        var botId: String
        var historyVersion: UInt64
        var minuteBucket: Int64
        var zoneId: String
        var usesNavigationLink: Bool
    }

    private struct OfflineKey: Hashable {
        var botId: String
        var historyVersion: UInt64
        var query: String
        var minuteBucket: Int64
        var usesNavigationLink: Bool
    }

    private struct OnlineKey: Hashable {
        var botId: String
        var historyVersion: UInt64
        var query: String
        var currentChatId: String
        var replyRevision: UInt64
        var minuteBucket: Int64
        var zoneId: String
        var usesNavigationLink: Bool
    }

    private struct AllWorkKey: Hashable {
        var botId: String
        var historyVersion: UInt64
        var query: String
        var minuteBucket: Int64
        var usesNavigationLink: Bool
    }

    private let summaryCache: TopicPlainSummaryCache
    private var browseCache: (key: BrowseKey, rows: [HistoryTopicListRow])?
    private var offlineCache: (key: OfflineKey, rows: [HistoryTopicListRow])?
    private var onlineCache: (key: OnlineKey, value: HistoryOnlineSearchProjection)?
    private var allWorkCache: (key: AllWorkKey, rows: [HistoryAllWorkRowModel])?

    /// Counters for cache-hit regression tests.
    private(set) var browseBuilds = 0
    private(set) var offlineBuilds = 0
    private(set) var onlineBuilds = 0
    private(set) var allWorkBuilds = 0

    init(summaryCache: TopicPlainSummaryCache = .shared) {
        self.summaryCache = summaryCache
    }

    static func minuteBucket(for nowMs: Int64) -> Int64 {
        nowMs / 60_000
    }

    func browseTopicRows(
        botId: String,
        snapshot: HistoryRecordsSnapshot,
        now: Int64 = nowMs(),
        zone: TimeZone = .current,
        usesNavigationLink: Bool
    ) -> [HistoryTopicListRow] {
        let bucket = Self.minuteBucket(for: now)
        let key = BrowseKey(
            botId: botId,
            historyVersion: snapshot.version,
            minuteBucket: bucket,
            zoneId: zone.identifier,
            usesNavigationLink: usesNavigationLink)
        if let cached = browseCache, cached.key == key {
            return cached.rows
        }
        browseBuilds += 1
        let rows = Self.buildBrowseTopicRows(
            botId: botId,
            segments: snapshot.segments,
            works: snapshot.work,
            now: now,
            zone: zone,
            usesNavigationLink: usesNavigationLink,
            summaryCache: summaryCache)
        browseCache = (key, rows)
        return rows
    }

    func offlineSearchRows(
        botId: String,
        query: String,
        snapshot: HistoryRecordsSnapshot,
        now: Int64 = nowMs(),
        usesNavigationLink: Bool
    ) -> [HistoryTopicListRow] {
        let bucket = Self.minuteBucket(for: now)
        let key = OfflineKey(
            botId: botId,
            historyVersion: snapshot.version,
            query: query,
            minuteBucket: bucket,
            usesNavigationLink: usesNavigationLink)
        if let cached = offlineCache, cached.key == key {
            return cached.rows
        }
        offlineBuilds += 1
        let rows = Self.buildOfflineSearchRows(
            botId: botId,
            query: query,
            segments: snapshot.segments,
            works: snapshot.work,
            now: now,
            usesNavigationLink: usesNavigationLink)
        offlineCache = (key, rows)
        return rows
    }

    func onlineSearchProjection(
        botId: String,
        query: String,
        reply: TopicSearchReply,
        replyRevision: UInt64,
        currentChatId: String,
        snapshot: HistoryRecordsSnapshot,
        now: Int64 = nowMs(),
        zone: TimeZone = .current,
        usesNavigationLink: Bool
    ) -> HistoryOnlineSearchProjection {
        let bucket = Self.minuteBucket(for: now)
        let key = OnlineKey(
            botId: botId,
            historyVersion: snapshot.version,
            query: query,
            currentChatId: currentChatId,
            replyRevision: replyRevision,
            minuteBucket: bucket,
            zoneId: zone.identifier,
            usesNavigationLink: usesNavigationLink)
        if let cached = onlineCache, cached.key == key {
            return cached.value
        }
        onlineBuilds += 1
        let value = Self.buildOnlineSearchProjection(
            botId: botId,
            query: query,
            reply: reply,
            currentChatId: currentChatId,
            segments: snapshot.segments,
            works: snapshot.work,
            now: now,
            zone: zone,
            usesNavigationLink: usesNavigationLink)
        onlineCache = (key, value)
        return value
    }

    func allWorkRows(
        botId: String,
        query: String,
        snapshot: HistoryRecordsSnapshot,
        now: Int64 = nowMs(),
        usesNavigationLink: Bool
    ) -> [HistoryAllWorkRowModel] {
        let bucket = Self.minuteBucket(for: now)
        let key = AllWorkKey(
            botId: botId,
            historyVersion: snapshot.version,
            query: query,
            minuteBucket: bucket,
            usesNavigationLink: usesNavigationLink)
        if let cached = allWorkCache, cached.key == key {
            return cached.rows
        }
        allWorkBuilds += 1
        let rows = Self.buildAllWorkRows(
            botId: botId,
            query: query,
            segments: snapshot.segments,
            works: snapshot.work,
            now: now,
            usesNavigationLink: usesNavigationLink)
        allWorkCache = (key, rows)
        return rows
    }

    // MARK: Pure O(S + W) Builders

    private static func indexSegments(_ segments: [BotSegment]) -> [String: BotSegment] {
        var byId: [String: BotSegment] = [:]
        byId.reserveCapacity(segments.count)
        for segment in segments where byId[segment.id] == nil {
            byId[segment.id] = segment
        }
        return byId
    }

    private static func indexWorks(_ works: [BotWork]) -> [String: BotWork] {
        var byId: [String: BotWork] = [:]
        byId.reserveCapacity(works.count)
        for work in works where byId[work.id] == nil {
            byId[work.id] = work
        }
        return byId
    }

    private static func nestedWorkRows(
        parentKey: String,
        workIds: [String],
        worksById: [String: BotWork],
        now: Int64,
        hideFirstTopSeparator: Bool,
        usesNavigationLink: Bool
    ) -> [HistoryNestedWorkRowModel] {
        let resolved = workIds.compactMap { worksById[$0] }
        guard !resolved.isEmpty else { return [] }
        let lastIdx = resolved.count - 1
        var out: [HistoryNestedWorkRowModel] = []
        out.reserveCapacity(resolved.count)
        for (idx, work) in resolved.enumerated() {
            let cue = workKindCue(work)
            let age = BotTime.ago(work.activityAt, now: now)
            out.append(
                HistoryNestedWorkRowModel(
                    rowKey: "\(parentKey)::\(work.id)",
                    workId: work.id,
                    title: singleLine(work.title),
                    subtitle: "\(cue) · \(age)",
                    glyph: HistoryWorkGlyphState(work: work),
                    isFirstChild: idx == 0,
                    isLastChild: idx == lastIdx,
                    hideTopSeparator: idx > 0 || hideFirstTopSeparator,
                    usesNavigationLink: usesNavigationLink))
        }
        return out
    }

    static func buildBrowseTopicRows(
        botId: String,
        segments: [BotSegment],
        works: [BotWork],
        now: Int64,
        zone: TimeZone = .current,
        usesNavigationLink: Bool,
        summaryCache: TopicPlainSummaryCache
    ) -> [HistoryTopicListRow] {
        let cards = historyTopicCards(
            works: works,
            segments: segments,
            botId: botId
        ) { segment in
            TopicDates.card(at: segment.closedAt ?? segment.lastAt ?? segment.openedAt, now: now, zone: zone)
        }
        guard !cards.isEmpty else { return [] }

        let segmentsById = indexSegments(segments)
        let worksById = indexWorks(works)

        var out: [HistoryTopicListRow] = []
        out.reserveCapacity(cards.count + works.count)
        for card in cards {
            let segment = card.segmentId.flatMap { segmentsById[$0] }
            let childRows = nestedWorkRows(
                parentKey: card.id,
                workIds: card.workIds,
                worksById: worksById,
                now: now,
                hideFirstTopSeparator: true,
                usesNavigationLink: usesNavigationLink)
            out.append(
                .topicHeader(
                    HistoryTopicHeaderRowModel(
                        id: card.id,
                        accessibilityId: "history-archived-\(card.segmentId ?? card.topicChatId)",
                        style: .browseCard,
                        topicChatId: card.topicChatId,
                        segmentId: card.segmentId,
                        entryId: segment?.range?.from ?? "",
                        title: card.title,
                        summaryPreview: summaryCache.preview(for: segment?.summary),
                        when: card.when,
                        topicOpen: card.topicOpen,
                        topicColourIndex: card.topicColourIndex,
                        selectTopicOnOpen: card.topicOpen,
                        hasChildren: !childRows.isEmpty)))
            for child in childRows {
                out.append(.topicWork(child))
            }
        }
        return out
    }

    static func buildOfflineSearchRows(
        botId: String,
        query: String,
        segments: [BotSegment],
        works: [BotWork],
        now: Int64,
        usesNavigationLink: Bool
    ) -> [HistoryTopicListRow] {
        let localTopics = TopicHitGroup.localMatches(segments, botId: botId, query: query)
        let workGroups = topicWorkGroups(
            works: works, segments: segments, botId: botId, query: query, includeCancelled: false)
        let workByChat = Dictionary(uniqueKeysWithValues: workGroups.map { ($0.topicChatId, $0) })
        let localChats = Set(localTopics.map(\.chatId))
        let extraWorkGroups = workGroups.filter { !localChats.contains($0.topicChatId) }

        guard !localTopics.isEmpty || !extraWorkGroups.isEmpty else { return [] }

        let segmentsById = indexSegments(segments)
        let worksById = indexWorks(works)
        var out: [HistoryTopicListRow] = []
        out.reserveCapacity(localTopics.count + extraWorkGroups.count + workGroups.reduce(0) { $0 + $1.workIds.count })

        for segment in localTopics {
            let matchedWorkIds = segment.isRange ? [] : (workByChat[segment.chatId]?.workIds ?? [])
            let childRows = nestedWorkRows(
                parentKey: "local:\(segment.id)",
                workIds: matchedWorkIds,
                worksById: worksById,
                now: now,
                hideFirstTopSeparator: true,
                usesNavigationLink: usesNavigationLink)
            out.append(
                .topicHeader(
                    HistoryTopicHeaderRowModel(
                        id: "local:\(segment.id)",
                        accessibilityId: nil,
                        style: .offlineLocalTopic,
                        topicChatId: segment.chatId,
                        segmentId: segment.id,
                        entryId: segment.range?.from ?? "",
                        title: singleLine(segment.cardTitle),
                        summaryPreview: nil,
                        when: "",
                        topicOpen: false,
                        topicColourIndex: nil,
                        selectTopicOnOpen: false,
                        hasChildren: !childRows.isEmpty)))
            for child in childRows {
                out.append(.topicWork(child))
            }
        }

        for group in extraWorkGroups {
            let segment = group.segmentId.flatMap { segmentsById[$0] }
            let title = group.topicTitle.map(singleLine).flatMap { $0.isEmpty ? nil : $0 } ?? "Earlier topic"
            let parentKey = "extra:\(group.topicChatId)"
            let childRows = nestedWorkRows(
                parentKey: parentKey,
                workIds: group.workIds,
                worksById: worksById,
                now: now,
                hideFirstTopSeparator: true,
                usesNavigationLink: usesNavigationLink)
            out.append(
                .topicHeader(
                    HistoryTopicHeaderRowModel(
                        id: parentKey,
                        accessibilityId: nil,
                        style: .offlineWorkGroup,
                        topicChatId: group.topicChatId,
                        segmentId: group.segmentId,
                        entryId: segment?.range?.from ?? "",
                        title: title,
                        summaryPreview: nil,
                        when: group.topicOpen ? "Open" : "",
                        topicOpen: group.topicOpen,
                        topicColourIndex: group.topicColourIndex,
                        selectTopicOnOpen: group.topicOpen,
                        hasChildren: !childRows.isEmpty)))
            for child in childRows {
                out.append(.topicWork(child))
            }
        }

        return out
    }

    static func buildOnlineSearchProjection(
        botId: String,
        query: String,
        reply: TopicSearchReply,
        currentChatId: String,
        segments: [BotSegment],
        works: [BotWork],
        now: Int64,
        zone: TimeZone = .current,
        usesNavigationLink: Bool
    ) -> HistoryOnlineSearchProjection {
        let groups = TopicHitGroup.group(reply.hits, segments: segments, currentChatId: currentChatId, zone: zone)
        let workGroups = topicWorkGroups(
            works: works, segments: segments, botId: botId, query: query, includeCancelled: false)
        let workByChat = Dictionary(uniqueKeysWithValues: workGroups.map { ($0.topicChatId, $0) })
        let hitChats = Set(groups.compactMap { $0.hits.first?.chatId })
        let extraWorkGroups = workGroups.filter { !hitChats.contains($0.topicChatId) }
        let worksById = indexWorks(works)

        let groupModels = groups.map { group in
            let groupChatId = group.hits.first?.chatId
            let matchedWorkIds = groupChatId.flatMap { workByChat[$0]?.workIds } ?? []
            let childRows = nestedWorkRows(
                parentKey: "hit:\(group.id)",
                workIds: matchedWorkIds,
                worksById: worksById,
                now: now,
                hideFirstTopSeparator: false,
                usesNavigationLink: usesNavigationLink)
            return HistoryOnlineHitGroupModel(
                id: group.id,
                title: group.title,
                when: group.when,
                hits: group.hits,
                works: childRows)
        }

        let extraModels = extraWorkGroups.map { group in
            let childRows = nestedWorkRows(
                parentKey: "online-extra:\(group.topicChatId)",
                workIds: group.workIds,
                worksById: worksById,
                now: now,
                hideFirstTopSeparator: true,
                usesNavigationLink: usesNavigationLink)
            return HistoryOnlineExtraWorkGroupModel(
                id: group.topicChatId,
                title: group.topicTitle.map(singleLine) ?? "Earlier topic",
                topicColourIndex: group.topicColourIndex,
                topicOpen: group.topicOpen,
                works: childRows)
        }

        return HistoryOnlineSearchProjection(
            groups: groupModels,
            extraWorkGroups: extraModels,
            missingCount: reply.unstored + reply.notIndexed)
    }

    static func buildAllWorkRows(
        botId: String,
        query: String,
        segments: [BotSegment],
        works: [BotWork],
        now: Int64,
        usesNavigationLink: Bool
    ) -> [HistoryAllWorkRowModel] {
        let entries = Cypher.allWorkEntries(
            works: works,
            segments: segments,
            botId: botId,
            query: query,
            includeCancelled: false)
        guard !entries.isEmpty else { return [] }
        let worksById = indexWorks(works)
        var out: [HistoryAllWorkRowModel] = []
        out.reserveCapacity(entries.count)
        for entry in entries {
            guard let work = worksById[entry.workId] else { continue }
            let topicTitle = entry.topicTitle.map(singleLine).flatMap { $0.isEmpty ? nil : $0 } ?? "Earlier topic"
            let cue = workKindCue(work)
            let age = BotTime.ago(entry.activityAt, now: now)
            out.append(
                HistoryAllWorkRowModel(
                    workId: work.id,
                    title: singleLine(work.title),
                    age: age,
                    subtitle: "\(topicTitle) · \(cue)",
                    topicColourIndex: entry.topicColourIndex,
                    glyph: HistoryWorkGlyphState(work: work),
                    usesNavigationLink: usesNavigationLink))
        }
        return out
    }
}

// MARK: - Stable action reference box (keeps leaf rows O(1) Equatable)

@MainActor
final class HistoryRowActions {
    var openTopic: (HistoryTopicHeaderRowModel) -> Void = { _ in }
    var openWork: ((String) -> Void)?
}

// MARK: - Main View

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
    @State private var replyRevision: UInt64 = 0
    @State private var searching = false
    @State private var failure: String?
    @State private var projectionMemo = HistoryProjectionMemo()
    @State private var rowActions = HistoryRowActions()

    var body: some View {
        let _ = syncRowActions()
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
                    .environment(\.defaultMinListRowHeight, 0)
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

    private func syncRowActions() {
        rowActions.openTopic = { header in
            openTopicHeader(header)
        }
        rowActions.openWork = onOpenWork
    }

    private var phoneListContent: some View {
        List {
            tabContent
        }
        .listStyle(.insetGrouped)
        .environment(\.defaultMinListRowHeight, 0)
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

    private var historySnapshot: HistoryRecordsSnapshot {
        model.data?.historySnapshot() ?? HistoryRecordsSnapshot()
    }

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
        let snapshot = historySnapshot
        let usesNavigationLink = onOpenWork == nil
        if trimmed.isEmpty {
            let rows = projectionMemo.browseTopicRows(
                botId: bot.id,
                snapshot: snapshot,
                usesNavigationLink: usesNavigationLink)
            if rows.isEmpty {
                Text("Topics and their work deliverables appear here. Search above across every topic.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                Section {
                    flattenedTopicRows(rows)
                } header: {
                    Text("Topics")
                }
            }
        } else if let failure {
            let rows = projectionMemo.offlineSearchRows(
                botId: bot.id,
                query: trimmed,
                snapshot: snapshot,
                usesNavigationLink: usesNavigationLink)
            Section {
                if rows.isEmpty {
                    ContentUnavailableView.search(text: trimmed)
                } else {
                    flattenedTopicRows(rows)
                }
            } header: {
                Text(failure)
            }
        } else if let reply {
            // Only online search hits render "This topic" grouping using the focused topic chat id.
            let currentChatId = model.focusedTopicChatId(for: bot)
            let projection = projectionMemo.onlineSearchProjection(
                botId: bot.id,
                query: trimmed,
                reply: reply,
                replyRevision: replyRevision,
                currentChatId: currentChatId,
                snapshot: snapshot,
                usesNavigationLink: usesNavigationLink)
            if projection.groups.isEmpty, projection.extraWorkGroups.isEmpty, !searching {
                ContentUnavailableView.search(text: trimmed)
            }
            ForEach(projection.groups) { group in
                Section {
                    ForEach(Array(group.hits.enumerated()), id: \.offset) { _, hit in
                        Button {
                            let latestSegments = model.data?.historySnapshot().segments ?? []
                            let latestCurrent = model.focusedTopicChatId(for: bot)
                            choose(TopicJump(hit: hit, segments: latestSegments, currentChatId: latestCurrent))
                        } label: {
                            HistoryHitRow(hit: hit)
                        }
                        .accessibilityIdentifier("history-hit-\(hit.entryId)")
                    }
                    ForEach(group.works) { workRow in
                        nestedWorkListRow(workRow, topInsetForFirst: 4)
                    }
                } header: {
                    HStack(alignment: .firstTextBaseline) {
                        Text(group.title)
                        Spacer()
                        if let when = group.when { Text(when) }
                    }
                }
            }
            ForEach(projection.extraWorkGroups) { group in
                Section {
                    ForEach(group.works) { workRow in
                        nestedWorkListRow(workRow, topInsetForFirst: 6)
                    }
                } header: {
                    HStack(spacing: 6) {
                        if let colourIndex = group.topicColourIndex {
                            TopicColourDot(colourIndex: colourIndex, size: 7)
                        }
                        Text(group.title)
                        Spacer()
                        if group.topicOpen { Text("Open") }
                    }
                }
            }
            if projection.missingCount > 0 {
                Text(
                    projection.missingCount == 1
                        ? "1 topic isn't searchable yet."
                        : "\(projection.missingCount) topics aren't searchable yet."
                )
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

    @ViewBuilder
    private func flattenedTopicRows(_ rows: [HistoryTopicListRow]) -> some View {
        ForEach(rows) { item in
            switch item {
            case .topicHeader(let header):
                HistoryTopicHeaderRow(row: header, actions: rowActions)
                    .equatable()
                    .listRowInsets(
                        EdgeInsets(
                            top: 10,
                            leading: 16,
                            bottom: header.hasChildren ? 6 : 10,
                            trailing: 16)
                    )
                    .listRowSeparator(header.hasChildren ? .hidden : .automatic, edges: .bottom)
            case .topicWork(let workRow):
                nestedWorkListRow(workRow, topInsetForFirst: 0)
            }
        }
    }

    private func nestedWorkListRow(_ row: HistoryNestedWorkRowModel, topInsetForFirst: CGFloat) -> some View {
        HistoryNestedWorkRow(row: row, actions: rowActions)
            .equatable()
            .listRowInsets(
                EdgeInsets(
                    top: row.isFirstChild ? topInsetForFirst : 0,
                    leading: 16,
                    bottom: row.isLastChild ? 10 : 0,
                    trailing: 16)
            )
            .listRowSeparator(row.hideTopSeparator ? .hidden : .automatic, edges: .top)
            .listRowSeparator(row.isLastChild ? .automatic : .hidden, edges: .bottom)
    }

    private func openTopicHeader(_ header: HistoryTopicHeaderRowModel) {
        let segments = model.data?.historySnapshot().segments ?? []
        if header.selectTopicOnOpen {
            model.selectWorkspaceTopic(botId: bot.id, chatId: header.topicChatId)
            choose(
                TopicJump(
                    segmentId: header.segmentId ?? header.topicChatId,
                    chatId: header.topicChatId,
                    entryId: "",
                    segments: segments,
                    currentChatId: header.topicChatId))
        } else {
            let currentChatId = model.focusedTopicChatId(for: bot)
            choose(
                TopicJump(
                    segmentId: header.segmentId ?? header.topicChatId,
                    chatId: header.topicChatId,
                    entryId: header.entryId,
                    segments: segments,
                    currentChatId: currentChatId))
        }
    }

    @ViewBuilder private var workContent: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let rows = projectionMemo.allWorkRows(
            botId: bot.id,
            query: trimmed,
            snapshot: historySnapshot,
            usesNavigationLink: onOpenWork == nil)
        if rows.isEmpty {
            if trimmed.isEmpty {
                Text("Delegated and orchestrated work across every topic appears here.")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
            } else {
                ContentUnavailableView.search(text: query)
            }
        } else {
            Section {
                ForEach(rows) { row in
                    HistoryAllWorkRow(row: row, actions: rowActions)
                        .equatable()
                }
            } header: {
                Text("All Work")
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
            replyRevision &+= 1
        } catch {
            guard !Task.isCancelled else { return }
            reply = nil
            failure = HistorySearchText.failure(error, host: model.deviceName(bot.hostDeviceId))
        }
    }
}

// MARK: - Equatable leaf row views (zero AppModel reads, zero parsing, zero scans)

private struct HistoryTopicHeaderRow: View, Equatable {
    let row: HistoryTopicHeaderRowModel
    let actions: HistoryRowActions

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.row == rhs.row && lhs.actions === rhs.actions
    }

    var body: some View {
        let button = Button {
            actions.openTopic(row)
        } label: {
            headerLabel
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)

        if let id = row.accessibilityId {
            button.accessibilityIdentifier(id)
        } else {
            button
        }
    }

    @ViewBuilder
    private var headerLabel: some View {
        switch row.style {
        case .browseCard:
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .center, spacing: 8) {
                    if let colourIndex = row.topicColourIndex {
                        TopicColourDot(colourIndex: colourIndex, size: 8)
                    } else {
                        Image(systemName: row.topicOpen ? "bubble.left" : "archivebox")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.textFaint)
                            .accessibilityHidden(true)
                    }
                    Text(row.title)
                        .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if !row.when.isEmpty {
                        Text(row.when)
                            .font(Theme.sans(12, relativeTo: .caption))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                if let summary = row.summaryPreview, !summary.isEmpty {
                    Text(summary)
                        .font(Theme.sans(13, relativeTo: .subheadline))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(2)
                }
            }

        case .offlineLocalTopic:
            Text(row.title)
                .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                .foregroundStyle(Theme.text)
                .frame(maxWidth: .infinity, alignment: .leading)

        case .offlineWorkGroup:
            HStack(spacing: 8) {
                if let colourIndex = row.topicColourIndex {
                    TopicColourDot(colourIndex: colourIndex, size: 8)
                } else {
                    Image(systemName: row.topicOpen ? "bubble.left" : "archivebox")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.textFaint)
                        .accessibilityHidden(true)
                }
                Text(row.title)
                    .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if !row.when.isEmpty {
                    Text(row.when)
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                }
            }
        }
    }
}

private struct HistoryNestedWorkRow: View, Equatable {
    let row: HistoryNestedWorkRowModel
    let actions: HistoryRowActions

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.row == rhs.row && lhs.actions === rhs.actions
    }

    var body: some View {
        let content = HStack(alignment: .center, spacing: 8) {
            HistoryWorkGlyph(state: row.glyph)
                .frame(width: 16)
            VStack(alignment: .leading, spacing: 1) {
                Text(row.title)
                    .font(Theme.sans(13.5, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Text(row.subtitle)
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.textMuted)
                    .monospacedDigit()
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if !row.usesNavigationLink {
                NoticeChevron()
            }
        }
        .padding(.vertical, 6)
        .padding(.leading, 15)
        .contentShape(Rectangle())
        .overlay(alignment: .leading) {
            Rectangle()
                .fill(Theme.border.opacity(0.65))
                .frame(width: 1)
                .padding(.leading, 4)
                .padding(.top, row.isFirstChild ? 2 : 0)
                .padding(.bottom, row.isLastChild ? 2 : 0)
        }

        if row.usesNavigationLink {
            NavigationLink(value: BotPage.workItem(row.workId)) {
                content
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("history-topic-work-\(row.workId)")
        } else {
            Button {
                actions.openWork?(row.workId)
            } label: {
                content
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("history-topic-work-\(row.workId)")
        }
    }
}

private struct HistoryAllWorkRow: View, Equatable {
    let row: HistoryAllWorkRowModel
    let actions: HistoryRowActions

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.row == rhs.row && lhs.actions === rhs.actions
    }

    var body: some View {
        let content = HStack(alignment: .firstTextBaseline, spacing: BoardRowMetrics.markGap) {
            HistoryWorkGlyph(state: row.glyph)
                .frame(width: BoardRowMetrics.mark)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(row.title)
                        .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(row.age)
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                        .fixedSize()
                }
                HStack(spacing: 5) {
                    if let colourIndex = row.topicColourIndex {
                        TopicColourDot(colourIndex: colourIndex, size: 7)
                    }
                    Text(row.subtitle)
                        .font(Theme.sans(12.5, relativeTo: .footnote))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                }
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())

        if row.usesNavigationLink {
            NavigationLink(value: BotPage.workItem(row.workId)) {
                content
            }
            .accessibilityIdentifier("history-work-\(row.workId)")
        } else {
            Button {
                actions.openWork?(row.workId)
            } label: {
                content
            }
            .tint(Theme.text)
            .accessibilityIdentifier("history-work-\(row.workId)")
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
