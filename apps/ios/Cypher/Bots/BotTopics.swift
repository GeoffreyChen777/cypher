// A workspace chat in topics (docs/design/workspace-segments.md): the Swift
// mirror of crates/proto/src/bot_topics.rs — the index (`botSegments`
// rows), the owner's decisions (`botDecisions` rows), the workspace's topic
// settings — and the rules both clients share through
// protocol/vectors/workspace-topics-v1.json: the timeline, card titles, the
// decisions' order, where a search hit opens.
//
// Every row is written by the workspace's host only, except a decision's
// two owner fields (`edit`, `undo`). Values a newer engine adds read as
// `unknown`, as serde's `#[serde(other)]` does.

import Foundation

enum TopicLimits {
    static let titleMax = 120
    static let summaryMax = 1_500
    static let decisionTextMax = 300
    static let decisionWordsMax = 200
    static let defaultIdleMinutes = 360
    /// The workspace settings' "New topic after" choices, minutes (0 = never).
    static let idleChoices: [(minutes: Int, label: String)] = [
        (120, "2 h"), (360, "6 h"), (720, "12 h"), (1440, "24 h"), (0, "Never"),
    ]
}

/// A string enum that reads values it doesn't know as `.unknown`.
protocol LenientEnum: RawRepresentable, Codable, Hashable, Sendable where RawValue == String {
    static var unknownCase: Self { get }
}

extension LenientEnum {
    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = Self(rawValue: raw) ?? Self.unknownCase
    }
}

enum SegmentState: String, LenientEnum {
    case open, closing, closed, unknown
    static var unknownCase: Self { .unknown }
}

enum SegmentReason: String, LenientEnum {
    case first, idle, size, owner, migration, unknown
    static var unknownCase: Self { .unknown }
}

enum SummaryState: String, LenientEnum {
    case none, pending, running, done, fallback, unknown
    static var unknownCase: Self { .unknown }
}

enum DecisionSource: String, LenientEnum {
    case agent, summary, unknown
    static var unknownCase: Self { .unknown }
}

/// A legacy doc's range: first and last entry id, inclusive.
struct SegmentRange: Codable, Hashable, Sendable {
    var from: String
    var to: String
}

/// One topic of a workspace chat (a `botSegments` row).
struct BotSegment: Codable, Hashable, Identifiable, Sendable {
    /// The chat id for a whole-doc topic; `<chatId>:<n>` for a range.
    var id: String
    var botId: String
    /// The doc (chat2 room) that holds it.
    var chatId: String
    var seq: Int
    var state: SegmentState = .open
    var reason: SegmentReason = .first
    var openedAt: Int64
    var closedAt: Int64?
    var range: SegmentRange?
    var firstAt: Int64?
    var lastAt: Int64?
    var entries: Int = 0
    var ownerMessages: Int = 0
    var bytes: Int64 = 0
    var title: String?
    var summary: String?
    var summaryState: SummaryState = .none
    var prev: String?
    var next: String?

    /// A range of a legacy doc rather than a whole doc.
    var isRange: Bool { range != nil || id != chatId }

    /// bot_topics.rs `card_title`: the title, else "Topic N".
    var cardTitle: String {
        let trimmed = title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? "Topic \(seq)" : trimmed
    }

    /// Its close pass is queued or running.
    var summarizing: Bool { summaryState == .pending || summaryState == .running }
}

extension BotSegment {
    private enum CodingKeys: String, CodingKey {
        case id, botId, chatId, seq, state, reason, openedAt, closedAt, range, firstAt, lastAt
        case entries, ownerMessages, bytes, title, summary, summaryState, prev, next
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        botId = try c.decode(String.self, forKey: .botId)
        chatId = try c.decode(String.self, forKey: .chatId)
        seq = try c.decode(Int.self, forKey: .seq)
        state = try c.decode(.state, or: .open)
        reason = try c.decode(.reason, or: .first)
        openedAt = try c.decode(Int64.self, forKey: .openedAt)
        closedAt = try c.decodeIfPresent(Int64.self, forKey: .closedAt)
        range = try c.decodeIfPresent(SegmentRange.self, forKey: .range)
        firstAt = try c.decodeIfPresent(Int64.self, forKey: .firstAt)
        lastAt = try c.decodeIfPresent(Int64.self, forKey: .lastAt)
        entries = try c.decode(.entries, or: 0)
        ownerMessages = try c.decode(.ownerMessages, or: 0)
        bytes = try c.decode(.bytes, or: 0)
        title = try c.decodeIfPresent(String.self, forKey: .title)
        summary = try c.decodeIfPresent(String.self, forKey: .summary)
        summaryState = try c.decode(.summaryState, or: .none)
        prev = try c.decodeIfPresent(String.self, forKey: .prev)
        next = try c.decodeIfPresent(String.self, forKey: .next)
    }
}

/// The owner's rewording (owner-written).
struct DecisionEdit: Codable, Hashable, Sendable {
    var text: String
    var at: Int64
}

/// An undo, or a restore with `undone: false` (owner-written).
struct DecisionUndo: Codable, Hashable, Sendable {
    var undone: Bool
    var at: Int64
}

/// One decision of the owner's (a `botDecisions` row; bot_topics.rs `BotDecision`,
/// named apart from the plan cards' `BotDecision` buttons).
struct TopicDecision: Codable, Hashable, Identifiable, Sendable {
    var id: String
    var botId: String
    /// When the owner said it.
    var at: Int64
    var recordedAt: Int64
    var text: String
    /// The owner's words, verbatim.
    var words: String
    var source: DecisionSource = .agent
    var segmentId: String
    var chatId: String
    var entryId: String?
    var supersedes: [String] = []
    var supersededBy: String?
    var edit: DecisionEdit?
    var undo: DecisionUndo?

    /// What the owner sees: their edit, else the text.
    var shownText: String {
        if let edit, !edit.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return edit.text }
        return text
    }

    /// Not undone and not superseded.
    var isActive: Bool { undo?.undone != true && supersededBy == nil }

    /// When it was undone, while it is.
    var undoneAt: Int64? { undo?.undone == true ? undo?.at : nil }
}

extension TopicDecision {
    private enum CodingKeys: String, CodingKey {
        case id, botId, at, recordedAt, text, words, source, segmentId, chatId, entryId
        case supersedes, supersededBy, edit, undo
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        botId = try c.decode(String.self, forKey: .botId)
        at = try c.decode(Int64.self, forKey: .at)
        recordedAt = try c.decode(Int64.self, forKey: .recordedAt)
        text = try c.decode(String.self, forKey: .text)
        words = try c.decode(String.self, forKey: .words)
        source = try c.decode(.source, or: .agent)
        segmentId = try c.decode(String.self, forKey: .segmentId)
        chatId = try c.decode(String.self, forKey: .chatId)
        entryId = try c.decodeIfPresent(String.self, forKey: .entryId)
        supersedes = try c.decode(.supersedes, or: [])
        supersededBy = try c.decodeIfPresent(String.self, forKey: .supersededBy)
        edit = try? c.decodeIfPresent(DecisionEdit.self, forKey: .edit)
        undo = try? c.decodeIfPresent(DecisionUndo.self, forKey: .undo)
    }
}

/// `Bot.topics`: when its chat starts a new topic.
struct TopicSettings: Codable, Hashable, Sendable {
    /// 0 = never on idle.
    var idleMinutes = TopicLimits.defaultIdleMinutes

    var isDefault: Bool { idleMinutes == TopicLimits.defaultIdleMinutes }

    init(idleMinutes: Int = TopicLimits.defaultIdleMinutes) { self.idleMinutes = idleMinutes }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        idleMinutes = try c.decode(.idleMinutes, or: TopicLimits.defaultIdleMinutes)
    }
}

// MARK: - The shared rules

/// What the workspace chat view shows, top to bottom (bot_topics.rs
/// `TimelineItem`).
enum TimelineItem: Hashable, Sendable {
    /// A closed (or closing) topic's card, by topic id.
    case card(String)
    /// The divider before the topic with this id.
    case divider(String)
    /// The current topic's transcript (`Bot.chatId`).
    case current(String)
}

enum Topics {
    /// bot_topics.rs `segments_of`: `botId`'s topics by `seq`.
    static func segments(_ segments: [BotSegment], of botId: String) -> [BotSegment] {
        segments.filter { $0.botId == botId }.sorted { ($0.seq, $0.id) < ($1.seq, $1.id) }
    }

    /// bot_topics.rs `timeline`: `bot`'s non-open topics by `seq`, a divider
    /// before each topic after the first, then the current chat. No rows:
    /// the current chat only. The current chat's own row is never a card.
    static func timeline(botId: String, chatId: String, segments: [BotSegment]) -> [TimelineItem] {
        let cards = Self.segments(segments, of: botId).filter { $0.state != .open && $0.id != chatId }
        var items: [TimelineItem] = []
        for (index, card) in cards.enumerated() {
            if index > 0 { items.append(.divider(card.id)) }
            items.append(.card(card.id))
        }
        if !cards.isEmpty { items.append(.divider(chatId)) }
        items.append(.current(chatId))
        return items
    }

    /// bot_topics.rs `active_decisions`: newest `at` first, ties by id.
    static func activeDecisions(_ decisions: [TopicDecision], of botId: String) -> [TopicDecision] {
        decisions.filter { $0.botId == botId && $0.isActive }
            .sorted { $0.at != $1.at ? $0.at > $1.at : $0.id < $1.id }
    }

    /// The chat that holds topic `segmentId`: itself, or a range's old chat.
    static func doc(of segmentId: String) -> String {
        String(segmentId.split(separator: ":", maxSplits: 1).first ?? Substring(segmentId))
    }
}

// MARK: - Cards and dividers

// The words below are cypher_proto's `topic_*` labels (crates/proto/src/
// bot_topics.rs), pinned by workspace-topics-v1.json `labels`.

/// "N min", "N h", "N days": a quiet stretch in its largest unit.
func topicQuietWords(_ ms: Int64) -> String {
    let minutes = max(ms / 60_000, 1)
    if minutes < 60 { return "\(minutes) min" }
    if minutes < 48 * 60 { return "\(minutes / 60) h" }
    return "\(minutes / (24 * 60)) days"
}

/// Why a topic started, for its divider (the desktop's `divider_reason`).
func topicDividerReason(_ segment: BotSegment, previous: BotSegment?) -> String? {
    let gap: String? = {
        guard let last = previous?.lastAt ?? previous?.closedAt, segment.openedAt > last else { return nil }
        return "after \(topicQuietWords(segment.openedAt - last)) quiet"
    }()
    switch segment.reason {
    case .idle: return gap ?? "after a quiet stretch"
    case .size: return "the last one grew long"
    case .owner: return "you started it"
    case .migration: return gap
    case .first, .unknown: return nil
    }
}

/// A card's size: "120 messages", "1 message"; nil when the row counts none.
func topicMessagesLabel(_ entries: Int) -> String? {
    entries > 0 ? (entries == 1 ? "1 message" : "\(entries) messages") : nil
}

/// A card's link to its decisions: "1 decision", "3 decisions".
func topicDecisionsLabel(_ count: Int) -> String {
    count == 1 ? "1 decision" : "\(count) decisions"
}

enum TopicDates {
    private static func formatter(_ format: String, _ zone: TimeZone) -> DateFormatter {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = zone
        f.dateFormat = format
        return f
    }

    /// "27 Nov 08:40–22:05" within a day, "26–27 Nov" within a month,
    /// "30 Nov – 2 Dec" across months, "27 Nov 08:40" for one time.
    static func span(first: Int64, last: Int64?, zone: TimeZone = .current) -> String {
        let from = Date(timeIntervalSince1970: Double(first) / 1000)
        let dayTime = formatter("d MMM HH:mm", zone)
        guard let last, last > first else { return dayTime.string(from: from) }
        let to = Date(timeIntervalSince1970: Double(last) / 1000)
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        if calendar.isDate(from, inSameDayAs: to) {
            return "\(dayTime.string(from: from))–\(formatter("HH:mm", zone).string(from: to))"
        }
        let month = formatter("yyyy-MM", zone)
        if month.string(from: from) == month.string(from: to) {
            return "\(formatter("d", zone).string(from: from))–\(formatter("d MMM", zone).string(from: to))"
        }
        let day = formatter("d MMM", zone)
        return "\(day.string(from: from)) – \(day.string(from: to))"
    }

    /// "New topic · Thu 28 Nov, 09:12".
    static func divider(at: Int64, zone: TimeZone = .current) -> String {
        guard at > 0 else { return "New topic" }
        let date = Date(timeIntervalSince1970: Double(at) / 1000)
        return "New topic · \(formatter("EEE d MMM, HH:mm", zone).string(from: date))"
    }
}

/// An earlier topic's folded card, as drawn.
struct TopicCardModel: Hashable, Identifiable, Sendable {
    var segment: BotSegment
    var when: String
    /// "120 messages".
    var size: String?
    var decisions: Int

    var id: String { segment.id }
    var title: String { segment.cardTitle }
    var summary: String? {
        segment.summary.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
    }
    var summarizing: Bool { segment.summarizing }
    var fallback: Bool { segment.summaryState == .fallback }

    init(_ segment: BotSegment, decisions: [TopicDecision], zone: TimeZone = .current) {
        self.segment = segment
        when = TopicDates.span(
            first: segment.firstAt ?? segment.openedAt, last: segment.lastAt ?? segment.closedAt, zone: zone)
        size = topicMessagesLabel(segment.entries)
        self.decisions = decisions.filter { $0.botId == segment.botId && $0.segmentId == segment.id }.count
    }
}

/// The hairline before a topic.
struct TopicDividerModel: Hashable, Identifiable, Sendable {
    var segmentId: String
    var label: String
    var reason: String?
    /// The chat whose digest "What the agent started with" shows; none for
    /// a legacy range.
    var digestChatId: String?

    var id: String { "divider-\(segmentId)" }
}

/// What leads the current topic: cards and dividers, as the timeline says.
enum TopicLeadItem: Hashable, Identifiable, Sendable {
    case card(TopicCardModel)
    case divider(TopicDividerModel)

    var id: String {
        switch self {
        case .card(let card): "card-\(card.id)"
        case .divider(let divider): divider.id
        }
    }
}

extension Topics {
    /// The timeline without its current transcript, as models.
    /// `currentPost` is the current doc's opening post (time and reason),
    /// which names the last divider while its row is on its way.
    static func lead(
        botId: String, chatId: String, segments all: [BotSegment], decisions: [TopicDecision],
        currentPost: (at: Int64, reason: SegmentReason)? = nil, zone: TimeZone = .current
    ) -> [TopicLeadItem] {
        let mine = segments(all, of: botId)
        func previous(_ id: String) -> BotSegment? {
            if let index = mine.firstIndex(where: { $0.id == id }) {
                return index > 0 ? mine[index - 1] : nil
            }
            return mine.last { $0.id != chatId }
        }
        return timeline(botId: botId, chatId: chatId, segments: all).compactMap { item in
            switch item {
            case .card(let id):
                return mine.first { $0.id == id }.map { .card(TopicCardModel($0, decisions: decisions, zone: zone)) }
            case .divider(let id):
                let row = mine.first { $0.id == id }
                var at: Int64 = 0
                var reason: String?
                if let row {
                    at = row.openedAt
                    reason = topicDividerReason(row, previous: previous(id))
                } else if let currentPost {
                    at = currentPost.at
                    let standIn = BotSegment(
                        id: id, botId: botId, chatId: id, seq: 0, reason: currentPost.reason,
                        openedAt: currentPost.at)
                    reason = topicDividerReason(standIn, previous: previous(id))
                }
                let digest: String? = row.map { $0.isRange ? nil : $0.chatId } ?? id
                return .divider(
                    TopicDividerModel(
                        segmentId: id, label: TopicDates.divider(at: at, zone: zone), reason: reason,
                        digestChatId: digest))
            case .current:
                return nil
            }
        }
    }

    /// The current doc's opening post: its time and reason.
    static func openingPost(_ entries: [MessageEntry], chatId: String) -> (at: Int64, reason: SegmentReason)? {
        for entry in entries.prefix(4) {
            for part in entry.parts {
                if case .post(_, _, .topic(let segmentId, _, let reason)) = part, segmentId == chatId {
                    return (entry.createdAt, reason)
                }
            }
        }
        return nil
    }

    /// `entries` from `from` to `to` (ids, inclusive): a legacy range. A
    /// start not loaded yet gives nothing, never the whole doc.
    static func rangeEntries(_ entries: [MessageEntry], from: String, to: String) -> [MessageEntry] {
        guard let start = entries.firstIndex(where: { $0.id == from }) else { return [] }
        let end = entries[start...].firstIndex { $0.id == to }.map { $0 + 1 } ?? entries.endIndex
        return Array(entries[start..<end])
    }
}

// MARK: - History search

/// One `SearchWorkspaceHistory` hit.
struct TopicHit: Codable, Hashable, Sendable {
    var segmentId: String
    var chatId: String
    var seq: Int = 0
    var entryId: String
    var at: Int64 = 0
    var role: String = "assistant"
    var excerpt: String = ""
    /// `[start, len]` in UTF-16 units of `excerpt`.
    var matches: [[Int]] = []
    var score: Double = 0

    init(
        segmentId: String, chatId: String, seq: Int = 0, entryId: String, at: Int64 = 0,
        role: String = "assistant", excerpt: String = "", matches: [[Int]] = [], score: Double = 0
    ) {
        self.segmentId = segmentId
        self.chatId = chatId
        self.seq = seq
        self.entryId = entryId
        self.at = at
        self.role = role
        self.excerpt = excerpt
        self.matches = matches
        self.score = score
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        segmentId = try c.decode(String.self, forKey: .segmentId)
        chatId = try c.decode(String.self, forKey: .chatId)
        seq = try c.decode(.seq, or: 0)
        entryId = try c.decode(String.self, forKey: .entryId)
        at = try c.decode(.at, or: 0)
        role = try c.decode(.role, or: "assistant")
        excerpt = try c.decode(.excerpt, or: "")
        matches = (try? c.decodeIfPresent([[Int]].self, forKey: .matches)) ?? []
        score = try c.decode(.score, or: 0)
    }

    /// The matched spans of `excerpt` (UTF-16 offsets, as the engine sends
    /// them), as String ranges; out-of-range or mid-character spans drop.
    var matchRanges: [Range<String.Index>] {
        let utf16 = excerpt.utf16
        return matches.compactMap { pair -> Range<String.Index>? in
            guard pair.count == 2, pair[1] > 0, pair[0] >= 0, pair[0] + pair[1] <= utf16.count else { return nil }
            let start = utf16.index(utf16.startIndex, offsetBy: pair[0])
            let end = utf16.index(start, offsetBy: pair[1])
            guard let from = start.samePosition(in: excerpt), let to = end.samePosition(in: excerpt) else {
                return nil
            }
            return from..<to
        }
    }

    /// The excerpt with its matches emphasised (neutral ink: weight, not colour).
    var highlighted: AttributedString {
        var text = AttributedString(excerpt)
        for range in matchRanges {
            guard let from = AttributedString.Index(range.lowerBound, within: text),
                let to = AttributedString.Index(range.upperBound, within: text)
            else { continue }
            text[from..<to].inlinePresentationIntent = .stronglyEmphasized
        }
        return text
    }
}

/// `SearchWorkspaceHistory`'s reply.
struct TopicSearchReply: Codable, Hashable, Sendable {
    var hits: [TopicHit] = []
    var unstored = 0
    var notIndexed = 0

    init(hits: [TopicHit] = [], unstored: Int = 0, notIndexed: Int = 0) {
        self.hits = hits
        self.unstored = unstored
        self.notIndexed = notIndexed
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        hits = try c.decode(.hits, or: [])
        unstored = try c.decode(.unstored, or: 0)
        notIndexed = try c.decode(.notIndexed, or: 0)
    }
}

/// Where a hit (or a decision's message) opens.
struct TopicJump: Hashable, Sendable {
    var segmentId: String
    /// The doc to load.
    var chatId: String
    /// A legacy range's entry bounds.
    var range: SegmentRange?
    var entryId: String
    /// In the topic the chat shows now: scroll there, load nothing.
    var current: Bool
    /// Words to highlight.
    var words: String?

    init(
        segmentId: String, chatId: String, entryId: String, segments: [BotSegment], currentChatId: String,
        words: String? = nil
    ) {
        self.segmentId = segmentId
        self.chatId = chatId
        self.entryId = entryId
        range = segments.first { $0.id == segmentId }?.range
        current = chatId == currentChatId && range == nil
        self.words = words
    }

    init(hit: TopicHit, segments: [BotSegment], currentChatId: String) {
        let first = hit.matchRanges.first.map { String(hit.excerpt[$0]) }
        self.init(
            segmentId: hit.segmentId, chatId: hit.chatId, entryId: hit.entryId, segments: segments,
            currentChatId: currentChatId, words: first)
    }
}

/// One topic's hits, as the search screen lists them.
struct TopicHitGroup: Hashable, Identifiable, Sendable {
    var segmentId: String
    var title: String
    var when: String?
    var hits: [TopicHit]
    var id: String { segmentId }

    /// `hits` grouped by topic in best-hit order (the reply is best first).
    static func group(
        _ hits: [TopicHit], segments: [BotSegment], currentChatId: String, zone: TimeZone = .current
    ) -> [TopicHitGroup] {
        var groups: [TopicHitGroup] = []
        for hit in hits {
            if let index = groups.firstIndex(where: { $0.segmentId == hit.segmentId }) {
                groups[index].hits.append(hit)
                continue
            }
            let row = segments.first { $0.id == hit.segmentId }
            let current = hit.segmentId == currentChatId
            let title = current ? "This topic" : row?.cardTitle ?? (hit.seq > 0 ? "Topic \(hit.seq)" : "Earlier")
            let when =
                current
                ? nil
                : row.map {
                    TopicDates.span(first: $0.firstAt ?? $0.openedAt, last: $0.lastAt ?? $0.closedAt, zone: zone)
                }
            groups.append(TopicHitGroup(segmentId: hit.segmentId, title: title, when: when, hits: [hit]))
        }
        return groups
    }

    /// The offline fallback: earlier topics whose title or summary holds
    /// every word of `query`, newest first.
    static func localMatches(_ segments: [BotSegment], botId: String, query: String) -> [BotSegment] {
        let words = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        guard !words.isEmpty else { return [] }
        return Topics.segments(segments, of: botId).filter { segment in
            let text = "\(segment.title ?? "") \(segment.summary ?? "")".lowercased()
            return words.allSatisfy { text.contains($0) }
        }.reversed()
    }
}

// MARK: - Decisions page

/// What the Decisions page lists: active decisions newest first (each with
/// the ones it replaced), and the undone ones, latest undo first.
struct DecisionsPageModel: Hashable, Sendable {
    struct Item: Hashable, Identifiable, Sendable {
        var decision: TopicDecision
        var replaced: [TopicDecision]
        var id: String { decision.id }
    }

    var active: [Item]
    var undone: [TopicDecision]

    init(_ decisions: [TopicDecision], botId: String, segmentId: String? = nil) {
        let inScope = { (d: TopicDecision) in segmentId == nil || d.segmentId == segmentId }
        active = Topics.activeDecisions(decisions, of: botId).filter(inScope).map { decision in
            Item(
                decision: decision,
                replaced: decisions.filter { $0.botId == botId && $0.supersededBy == decision.id })
        }
        undone = decisions.filter { $0.botId == botId && $0.undoneAt != nil && inScope($0) }
            .sorted { ($0.undoneAt ?? 0, $1.id) > ($1.undoneAt ?? 0, $0.id) }
    }

    var isEmpty: Bool { active.isEmpty && undone.isEmpty }

    /// Why an edit can't go, nil when it can: 1–300 characters.
    static func editError(_ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty { return "A decision needs some words. Undo it instead." }
        if text.count > TopicLimits.decisionTextMax {
            return "Keep it under \(TopicLimits.decisionTextMax) characters."
        }
        return nil
    }
}
