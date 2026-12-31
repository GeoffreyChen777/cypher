// A workspace chat as one timeline (docs/design/workspace-segments.md
// §8.2): above the current topic's first message, its earlier topics as
// quiet cards (oldest at the top) with a divider before each topic after
// the first. A card rests on its date, its title, two lines of its summary
// and one faint line counting the owner's decisions; a tap anywhere on it —
// its one gesture — opens the rest in place: the whole summary and every
// decision. The resting abstract, a decision and the owner's words are plain
// text (TopicPlain.swift: no `###`, `**` or backticks); the open card draws
// the whole summary as markdown, in the transcript's own blocks. The
// card's icon buttons are always there, so nothing reflows. The cards come
// from the `botSegments` rows alone, so they show with nothing loaded; the
// icon button at a card's trailing edge loads that topic's sealed doc once
// (TopicDocCache) and reads it, read-only, on a page of its own. The
// divider's "What I was handed" asks the host for the frozen digest the
// first time it opens.
//
// Neutral ink only: no accent colour for cards, dividers or decisions. No
// option behind a long press or a menu: the ways in are small visible icon
// buttons, all one height, and every size follows Dynamic Type.

import SwiftUI

/// Reference box holding the callbacks for earlier-topic cards and dividers so
/// `TopicLeadContext` stays `Equatable` by object identity and `SessionView.body`
/// never churns `TranscriptView`'s environment with fresh closure instances.
@MainActor
final class TopicLeadActionBox {
    var open: (BotSegment) -> Void
    var retry: (String) -> Void
    var digest: (String) async throws -> String?

    init(
        open: @escaping (BotSegment) -> Void = { _ in },
        retry: @escaping (String) -> Void = { _ in },
        digest: @escaping (String) async throws -> String? = { _ in nil }
    ) {
        self.open = open
        self.retry = retry
        self.digest = digest
    }
}

/// What the transcript draws above a workspace's current topic, and what
/// its cards can do.
struct TopicLeadContext: Equatable {
    var items: [TopicLeadItem]
    var actions: TopicLeadActionBox
    /// Monotonic token from `TopicLeadMemo` enabling O(1) equality when the
    /// lead items did not change between `SessionView.body` passes.
    var cacheToken: UInt64?

    /// Show the topic's conversation, read-only.
    @MainActor var open: (BotSegment) -> Void { actions.open }
    /// "Summarize again" on a fallback summary.
    @MainActor var retry: (String) -> Void { actions.retry }
    /// The frozen digest of a topic's chat (nil: none), from its host.
    @MainActor var digest: (String) async throws -> String? { actions.digest }

    init(items: [TopicLeadItem], actions: TopicLeadActionBox, cacheToken: UInt64? = nil) {
        self.items = items
        self.actions = actions
        self.cacheToken = cacheToken
    }

    @MainActor
    init(
        items: [TopicLeadItem],
        open: @escaping (BotSegment) -> Void,
        retry: @escaping (String) -> Void,
        digest: @escaping (String) async throws -> String?
    ) {
        self.items = items
        self.actions = TopicLeadActionBox(open: open, retry: retry, digest: digest)
        self.cacheToken = nil
    }

    static func == (lhs: TopicLeadContext, rhs: TopicLeadContext) -> Bool {
        guard lhs.actions === rhs.actions else { return false }
        if let l = lhs.cacheToken, let r = rhs.cacheToken, l == r {
            return true
        }
        return lhs.items == rhs.items
    }
}

/// Memoizes `Topics.lead` across `SessionView.body` re-evaluations and across
/// open parallel topic switches within the same workspace: the archived card +
/// divider prefix is built ONCE per `(botId, segments/decisions, zone, year)`,
/// and switching to another open topic appends only its single trailing divider.
@MainActor
final class TopicLeadMemo {
    private struct CurrentPostKey: Hashable {
        var at: Int64
        var reason: SegmentReason
    }

    private struct PrefixCache {
        var botId: String
        var recordsVersion: UInt64?
        var segments: [BotSegment]?
        var decisions: [TopicDecision]?
        var zoneId: String
        var year: Int
        var mine: [BotSegment]
        var indexById: [String: Int]
        var archivedIds: Set<String>
        var items: [TopicLeadItem]
    }

    private struct ChatKey: Hashable {
        var chatId: String
        var currentPost: CurrentPostKey?
    }

    private var prefix: PrefixCache?
    private var byChat: [ChatKey: (items: [TopicLeadItem], token: UInt64)] = [:]
    private var nextToken: UInt64 = 1
    /// Count of archived prefix rebuilds (tests).
    private(set) var prefixBuilds = 0
    /// Count of per-chat lead assemblies (tests).
    private(set) var leadBuilds = 0

    func resolve(
        botId: String,
        chatId: String,
        segments: [BotSegment],
        decisions: [TopicDecision],
        recordsVersion: UInt64? = nil,
        currentPost: (at: Int64, reason: SegmentReason)? = nil,
        zone: TimeZone = .current,
        now: Int64 = TopicDates.now
    ) -> (items: [TopicLeadItem], token: UInt64) {
        let year = TopicDates.year(of: now, zone: zone)
        let zoneId = zone.identifier
        let prefixMatches: Bool = {
            guard let cached = prefix, cached.botId == botId, cached.zoneId == zoneId, cached.year == year else {
                return false
            }
            if let version = recordsVersion, let cachedVersion = cached.recordsVersion {
                return version == cachedVersion
            }
            return cached.segments == segments && cached.decisions == decisions
        }()

        if !prefixMatches {
            let built = Topics.archivedLeadPrefix(
                botId: botId, segments: segments, decisions: decisions, zone: zone, now: now)
            prefix = PrefixCache(
                botId: botId,
                recordsVersion: recordsVersion,
                segments: recordsVersion == nil ? segments : nil,
                decisions: recordsVersion == nil ? decisions : nil,
                zoneId: zoneId,
                year: year,
                mine: built.mine,
                indexById: built.indexById,
                archivedIds: built.archivedIds,
                items: built.items)
            byChat.removeAll(keepingCapacity: true)
            prefixBuilds += 1
        }

        let postKey = currentPost.map { CurrentPostKey(at: $0.at, reason: $0.reason) }
        let chatKey = ChatKey(chatId: chatId, currentPost: postKey)
        if let hit = byChat[chatKey] {
            return hit
        }

        leadBuilds += 1
        let items: [TopicLeadItem]
        if let cached = prefix {
            if cached.items.isEmpty {
                items = []
            } else if !cached.archivedIds.contains(chatId) {
                let divider = Topics.trailingDivider(
                    botId: botId, chatId: chatId, mine: cached.mine, indexById: cached.indexById,
                    currentPost: currentPost, zone: zone)
                var combined = cached.items
                combined.append(.divider(divider))
                items = combined
            } else {
                items = Topics.lead(
                    botId: botId, chatId: chatId, segments: segments, decisions: decisions,
                    currentPost: currentPost, zone: zone, now: now)
            }
        } else {
            items = []
        }

        let token = nextToken
        nextToken &+= 1
        if byChat.count >= 16 {
            byChat.removeAll(keepingCapacity: true)
        }
        let result = (items: items, token: token)
        byChat[chatKey] = result
        return result
    }
}

extension EnvironmentValues {
    /// A workspace chat's earlier topics, drawn above its current one.
    @Entry var transcriptTopicLead: TopicLeadContext? = nil
    /// An entry the transcript should land on once it is in (a search hit,
    /// a decision's message), with a token so the same entry can be asked
    /// for again.
    @Entry var transcriptRevealEntry: TranscriptReveal? = nil
}

/// A request to land a transcript on one entry.
struct TranscriptReveal: Hashable {
    var entryId: String
    var token = 0
}

/// The cards and dividers above the current topic.
struct TopicLeadView: View {
    let lead: TopicLeadContext

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(lead.items) { item in
                switch item {
                case .card(let card): TopicCardView(card: card, lead: lead)
                case .divider(let divider): TopicDividerView(divider: divider, lead: lead)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 12)
        .padding(.bottom, 4)
        .accessibilityIdentifier("topic-lead")
    }
}

/// An earlier topic, quiet (docs/design/workspace-segments.md §8.2): its
/// date and title on one line, two lines of its summary that end at a whole
/// sentence, and — when it holds decisions — one faint line counting them
/// ("5 decisions · open to read"). A tap anywhere on the card opens it in
/// place — the whole summary, every decision with its verbatim words, and
/// what the topic was made of. The icon at its trailing edge opens the
/// conversation.
///
/// The abstract is cut once, by the shared rule, to the columns this card
/// really has: the width the layout gives the abstract and the size its
/// text is drawn in at the current Dynamic Type setting
/// (`TopicLimits.abstractCols(width:fontPx:)`), then checked against the
/// text as drawn (`TopicAbstractLayout`). The line limit stays under it as
/// a net and is not what ends the text.
struct TopicCardView: View {
    let card: TopicCardModel
    let lead: TopicLeadContext
    @State private var expanded = false
    /// The width the layout gives the abstract; nil until it has said.
    @State private var abstractWidth: CGFloat?
    @State private var abstractMemo = TopicAbstractMemo(shared: .shared)
    /// The abstract's text size as drawn: `TopicAbstractLayout.fontPoints`
    /// through the `.footnote` metrics, as `Theme.sans(_:relativeTo:)` does.
    @ScaledMetric(relativeTo: .footnote) private var abstractFontPx: CGFloat = TopicAbstractLayout.fontPoints

    /// `expanded`: whether the card starts open (a snapshot of the open
    /// card; the timeline always starts it folded).
    @MainActor
    init(card: TopicCardModel, lead: TopicLeadContext, expanded: Bool = false) {
        self.card = card
        self.lead = lead
        _expanded = State(initialValue: expanded)
        _abstractWidth = State(initialValue: TopicAbstractCache.shared.lastMeasuredWidth)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            head
            summary
            if !expanded, let count = card.countLine {
                // The faintest ink on the card: the decisions are the open
                // card's, and the card's own tap is the way to them.
                Text(count)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                    .lineLimit(1)
                    .accessibilityIdentifier("topic-count-\(card.id)")
            }
            if expanded, card.decisions > 0 {
                Rectangle().fill(Theme.border).frame(height: 0.5)
                    .padding(.vertical, 2)
                decisions
            }
            if expanded, !card.detail.isEmpty {
                Text(card.detail)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
        .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        .onTapGesture { withAnimation(.easeOut(duration: 0.16)) { expanded.toggle() } }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("topic-card-\(card.id)")
        .accessibilityAction(named: expanded ? "Show less" : "Show the whole topic") { expanded.toggle() }
    }

    /// The date, the title, and the ways in — every button one height.
    private var head: some View {
        HStack(alignment: .center, spacing: Theme.iconButtonGap) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if !card.date.isEmpty {
                    Text(card.date)
                        .font(Theme.sans(12, relativeTo: .footnote))
                        .foregroundStyle(Theme.textFaint)
                        .fixedSize(horizontal: true, vertical: false)
                }
                Text(card.title)
                    .font(Theme.sans(14, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(expanded ? nil : 2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if card.fallback {
                TopicCardIcon(symbol: "arrow.clockwise", label: "Summarize again") { lead.retry(card.id) }
                    .accessibilityIdentifier("topic-retry-\(card.id)")
            }
            TopicCardIcon(symbol: "text.bubble", label: "Show conversation") { lead.open(card.segment) }
                .accessibilityIdentifier("topic-show-\(card.id)")
        }
    }

    /// Two lines of the summary at rest, as plain text; all of it once open,
    /// as markdown (headings, lists, emphasis, code and links laid out as the
    /// transcript lays them out) at the card's 13 pt, in its muted ink.
    @ViewBuilder private var summary: some View {
        if let whole = card.summary, expanded {
            MemoryMarkdown(text: whole, cacheKey: "topic-md/\(card.id)")
                // The card's own size and its quiet, neutral ink.
                .environment(\.markdownTone, .card(size: abstractFontPx))
                .accessibilityIdentifier("topic-summary-\(card.id)")
        } else if card.summary != nil {
            TopicAbstractText(text: abstract, lines: TopicLimits.abstractLines)
                // The whole width the card gives its text, whatever the
                // text in it: that is the width the abstract is cut to.
                .frame(maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self) {
                    ($0.size.width * 2).rounded() / 2
                } action: {
                    if $0 > 0 { TopicAbstractCache.shared.lastMeasuredWidth = $0 }
                    if abstractWidth != $0 { abstractWidth = $0 }
                }
        } else if let note = card.summaryNote {
            Text(note)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textFaint)
        }
    }

    /// The resting card's abstract: the rule's, on this card's own columns.
    private var abstract: String {
        guard let summary = card.summary else { return "" }
        // Until the layout has said how wide the card is (its first pass):
        // a wide card's columns, under the line limit.
        guard let width = abstractWidth, width > 0 else {
            return abstractMemo.text(.init(summary: summary, width: 0, fontPx: 0)) {
                card.abstract(cols: TopicLimits.abstractCols).text
            }
        }
        let fontPx = abstractFontPx
        return abstractMemo.text(.init(summary: summary, width: width, fontPx: fontPx)) {
            let cols = TopicLimits.abstractCols(width: Double(width), fontPx: Double(fontPx))
            return card.abstract(cols: cols) {
                TopicAbstractLayout.fitsLines($0, maxLines: TopicLimits.abstractLines, width: width, fontPx: fontPx)
            }.text
        }
    }

    /// The decisions themselves, on the open card only: every one of them,
    /// each with the words the owner said it in, with room between them.
    private var decisions: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForEach(card.decisionRows) { decision in
                decisionRow(decision)
            }
        }
    }

    /// One decision as plain text (`topicPlainParagraph`), and the owner's
    /// own words under it behind a thin rule.
    private func decisionRow(_ decision: TopicDecision) -> some View {
        let words = topicPlainParagraph(decision.words)
        return VStack(alignment: .leading, spacing: 5) {
            Text(topicPlainParagraph(decision.shownText))
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
            if !words.isEmpty {
                Text(words)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.leading, 8)
                    .overlay(alignment: .leading) {
                        Rectangle().fill(Theme.border).frame(width: 1.5)
                    }
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// A card's summary text: the abstract at rest (`lines` of it at most, the
/// net under the rule's own cut), the whole summary once open.
struct TopicAbstractText: View {
    let text: String
    var lines: Int?

    var body: some View {
        Text(text)
            .font(Theme.sans(TopicAbstractLayout.fontPoints, relativeTo: .footnote))
            .foregroundStyle(Theme.textMuted)
            .lineLimit(lines)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// How `TopicAbstractText` is really drawn, for the check under the rule's
/// estimate (`topicFittedAbstract`): the lines a text takes in the card's
/// width, in the abstract's own face and size.
enum TopicAbstractLayout {
    /// The abstract's text size at the default Dynamic Type setting.
    static let fontPoints: CGFloat = 13

    /// Reusable main-actor TextKit 1 scratch stack + font cache so cold
    /// `TopicLead` scroll and `topicFittedAbstract`'s shrink loop never
    /// allocate fresh `UIFont` / `NSTextStorage` / `NSLayoutManager` /
    /// `NSTextContainer` instances on every candidate check.
    @MainActor
    private final class ScratchStack {
        static let shared = ScratchStack()

        let paragraphStyle: NSParagraphStyle
        let storage = NSTextStorage()
        let manager = NSLayoutManager()
        let container = NSTextContainer(size: .zero)
        private var fonts: [Int: UIFont] = [:]

        private init() {
            let style = NSMutableParagraphStyle()
            style.lineBreakMode = .byWordWrapping
            style.lineBreakStrategy = .standard
            self.paragraphStyle = style
            container.lineFragmentPadding = 0
            manager.addTextContainer(container)
            storage.addLayoutManager(manager)
        }

        func font(_ fontPx: CGFloat) -> UIFont {
            let key = Int((fontPx * 4).rounded())
            if let cached = fonts[key] {
                return cached
            }
            let resolved = UIFont(name: "Geist-Regular", size: fontPx) ?? Theme.sansUI(fontPx)
            if fonts.count >= 32 {
                fonts.removeAll(keepingCapacity: true)
            }
            fonts[key] = resolved
            return resolved
        }

        func lineCount(_ text: String, width: CGFloat, fontPx: CGFloat, limit: Int? = nil) -> Int {
            guard !text.isEmpty, width > 0, fontPx > 0 else { return 0 }
            container.size = CGSize(width: width, height: .greatestFiniteMagnitude)
            let attrs: [NSAttributedString.Key: Any] = [
                .font: font(fontPx),
                .paragraphStyle: paragraphStyle,
            ]
            storage.beginEditing()
            storage.replaceCharacters(in: NSRange(location: 0, length: storage.length), with: text)
            storage.setAttributes(attrs, range: NSRange(location: 0, length: storage.length))
            storage.endEditing()
            let glyphs = manager.numberOfGlyphs
            var lines = 0
            var glyph = 0
            while glyph < glyphs {
                var fragment = NSRange()
                manager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: &fragment)
                glyph = max(NSMaxRange(fragment), glyph + 1)
                lines += 1
                if let limit, lines > limit {
                    return lines
                }
            }
            return lines
        }
    }

    /// `Theme.sans(_:relativeTo:)`'s regular face at `fontPx`, the size
    /// already scaled.
    @MainActor
    static func font(_ fontPx: CGFloat) -> UIFont {
        ScratchStack.shared.font(fontPx)
    }

    /// The lines `text` wraps to in `width`, drawn at `fontPx`.
    @MainActor
    static func lines(_ text: String, width: CGFloat, fontPx: CGFloat) -> Int {
        ScratchStack.shared.lineCount(text, width: width, fontPx: fontPx)
    }

    /// Whether `text` wraps to at most `maxLines` lines in `width` at `fontPx`,
    /// stopping TextKit line-fragment layout as soon as `maxLines` is exceeded.
    @MainActor
    static func fitsLines(_ text: String, maxLines: Int, width: CGFloat, fontPx: CGFloat) -> Bool {
        ScratchStack.shared.lineCount(text, width: width, fontPx: fontPx, limit: maxLines) <= maxLines
    }
}

/// Bounded main-actor cache of fitted card abstracts keyed by
/// `(summary, quantizedWidth, quantizedFontPx)` so already-measured topic
/// cards skip `topicPlainParagraph` and TextKit 1 `NSLayoutManager` work
/// across scrolling and topic switches.
@MainActor
final class TopicAbstractCache {
    static let shared = TopicAbstractCache()

    struct Key: Hashable {
        var summary: String
        var widthHalfPt: Int
        var fontHalfPt: Int
    }

    private var entries: [Key: String] = [:]
    private var order: [Key] = []
    private let maxEntries: Int
    /// Count of cache misses computed (tests).
    private(set) var builds = 0
    /// Number of currently cached entries (tests).
    var count: Int { entries.count }
    /// Last measured abstract text width so newly mounted cards in the same
    /// window hit the fitted cache on frame 0 without a width-0 reflow pass.
    var lastMeasuredWidth: CGFloat?

    init(maxEntries: Int = 256) {
        self.maxEntries = max(1, maxEntries)
    }

    static func quantize(_ value: CGFloat) -> Int {
        guard value.isFinite, value > 0 else { return 0 }
        return Int((value * 2).rounded())
    }

    func text(summary: String, width: CGFloat, fontPx: CGFloat, make: () -> String) -> String {
        let key = Key(
            summary: summary,
            widthHalfPt: Self.quantize(width),
            fontHalfPt: Self.quantize(fontPx))
        if let hit = entries[key] {
            return hit
        }
        builds += 1
        let built = make()
        entries[key] = built
        order.append(key)
        if order.count > maxEntries {
            let evicted = order.removeFirst()
            entries.removeValue(forKey: evicted)
        }
        return built
    }

    func removeAll() {
        entries.removeAll(keepingCapacity: false)
        order.removeAll(keepingCapacity: false)
        builds = 0
        lastMeasuredWidth = nil
    }
}

/// One card's fitted abstract, kept while its summary, its width and its
/// text size stay what they were: a card's body runs far more often than
/// any of the three changes, and the fit measures text. Optionally backed by
/// a shared `TopicAbstractCache` so remounted cards do zero TextKit work.
@MainActor
final class TopicAbstractMemo {
    struct Key: Equatable {
        var summary: String?
        var width: CGFloat
        var fontPx: CGFloat
    }

    private let shared: TopicAbstractCache?
    private var kept: (key: Key, text: String)?

    init(shared: TopicAbstractCache? = nil) {
        self.shared = shared
    }

    func text(_ key: Key, make: () -> String) -> String {
        if let kept, kept.key == key { return kept.text }
        let text: String
        if let shared, let summary = key.summary {
            text = shared.text(summary: summary, width: key.width, fontPx: key.fontPx, make: make)
        } else {
            text = make()
        }
        kept = (key, text)
        return text
    }
}

/// A card's way in: a small icon button in the native style, its round wash
/// and glyph growing with Dynamic Type so that every button on a card keeps
/// the same height at any text size.
private struct TopicCardIcon: View {
    let symbol: String
    let label: String
    let action: () -> Void
    @ScaledMetric(relativeTo: .footnote) private var side: CGFloat = 30

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(.footnote, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: side, height: side)
                .background(Theme.text.opacity(0.05), in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}

/// The hairline before a topic, as one row: when it started, why, and — on
/// that same row — the way into the digest its agent was handed. The digest
/// itself opens underneath, fetched from the host the first time.
struct TopicDividerView: View {
    let divider: TopicDividerModel
    let lead: TopicLeadContext
    @State private var expanded = false
    @State private var digest: Result<String?, Error>?

    var body: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                rule
                VStack(spacing: 1) {
                    Text(divider.label)
                        .font(Theme.sans(11.5, relativeTo: .caption2))
                        .foregroundStyle(Theme.textMuted)
                        .fixedSize(horizontal: false, vertical: true)
                    second
                }
                .layoutPriority(1)
                rule
            }
            if expanded, divider.digestChatId != nil {
                Text(digestText)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(10)
                    .background(Theme.text.opacity(0.04), in: RoundedRectangle(cornerRadius: 10))
                    .textSelection(.enabled)
            }
        }
        .padding(.vertical, 4)
        .accessibilityIdentifier("topic-divider-\(divider.segmentId)")
        .task(id: expanded) {
            guard expanded, digest == nil, let chatId = divider.digestChatId else { return }
            do {
                digest = .success(try await lead.digest(chatId))
            } catch {
                digest = .failure(error)
            }
        }
    }

    /// Why the topic started, and the digest disclosure beside it.
    @ViewBuilder private var second: some View {
        HStack(spacing: 4) {
            if let reason = divider.reason {
                Text(divider.digestChatId == nil ? reason : "\(reason) ·")
                    .fixedSize(horizontal: false, vertical: true)
            }
            if divider.digestChatId != nil {
                Button {
                    withAnimation(.easeOut(duration: 0.16)) { expanded.toggle() }
                } label: {
                    HStack(spacing: 3) {
                        Text("What I was handed")
                            .fixedSize(horizontal: false, vertical: true)
                        Image(systemName: "chevron.down")
                            .font(.system(size: 8, weight: .semibold))
                            .rotationEffect(.degrees(expanded ? 0 : -90))
                            .accessibilityHidden(true)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("topic-digest-\(divider.segmentId)")
            }
        }
        .font(Theme.sans(11, relativeTo: .caption2))
        .foregroundStyle(Theme.textFaint)
    }

    private var rule: some View {
        Rectangle().fill(Theme.border).frame(height: 0.5)
    }

    private var digestText: String {
        switch digest {
        case .none: "Loading…"
        case .success(let text?): text
        case .success(nil): "Nothing: this topic started without a digest."
        case .failure(let error): "Couldn't load it: \(error.localizedDescription)"
        }
    }
}

/// An earlier topic's conversation, read-only: its doc pulled once over
/// HTTPS (or read from the cache), a legacy range showing only its own
/// entries, landing on `entryId` when given.
struct TopicConversationPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelClose) private var rightPanelClose
    @Environment(\.rightPanelIsSubpage) private var isSubpage
    @Environment(\.dismiss) private var dismiss
    let botId: String
    let segmentId: String
    var entryId: String?

    @State private var store: SessionStore?
    @State private var failure: String?
    @State private var scroll = ScrollState()

    var body: some View {
        let segment = model.botRecords.segments.first { $0.id == segmentId && $0.botId == botId }
        let pageTitle = segment?.cardTitle ?? "Topic"
        let topicChatId = segment?.chatId ?? Topics.doc(of: segmentId)
        let executedWorks = model.data?.executedWorks(in: topicChatId) ?? []
        VStack(spacing: 0) {
            if hostedInGlassPanel {
                RightPanelHeader(
                    title: pageTitle,
                    symbol: "clock.arrow.trianglehead.counterclockwise.rotate.90",
                    showBack: isSubpage,
                    onBack: isSubpage ? { dismiss() } : nil,
                    closeIdentifier: "board-close",
                    onClose: rightPanelClose.map { action in { action() } })
            }
            Group {
                if let store {
                    VStack(spacing: 0) {
                        if let summary = segment?.summary, !summary.isEmpty {
                            Text(summary)
                                .font(Theme.sans(13))
                                .foregroundStyle(Theme.textMuted)
                                .lineLimit(4)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 16)
                                .padding(.vertical, 10)
                            Divider()
                        }
                        if !executedWorks.isEmpty {
                            executedWorksStrip(executedWorks)
                            Divider()
                        }
                        TranscriptView(store: store, chatId: store.chatId, scroll: scroll)
                            .environment(\.transcriptRevealEntry, entryId.map { TranscriptReveal(entryId: $0) })
                            // The line the transcript's bottom pad meets while
                            // pinned (SessionView and SideChatSheet report their
                            // composer's top edge). With none reported, every
                            // geometry change re-jumped to the last row and the
                            // jumps fed each other: the page hung on open.
                            .safeAreaBar(edge: .bottom, spacing: 0) {
                                Color.clear
                                    .frame(height: 0)
                                    .onGeometryChange(for: CGFloat.self) {
                                        $0.frame(in: .global).minY
                                    } action: { [scroll] new in
                                        scroll.updateInsetTop(new)
                                    }
                            }
                    }
                } else if let failure {
                    ContentUnavailableView(
                        "Not on this device yet", systemImage: "bubble.left.and.text.bubble.right",
                        description: Text(failure))
                } else {
                    VStack(spacing: 12) {
                        CypherPulse()
                        Text("Opening the topic…")
                            .font(Theme.sans(12))
                            .foregroundStyle(Theme.textFaint)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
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
        .navigationTitle(pageTitle)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(hostedInGlassPanel ? .hidden : .automatic, for: .navigationBar)
        .task(id: segmentId) { await load(segment) }
    }

    private func executedWorksStrip(_ works: [BotWork]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Work")
                .font(Theme.sans(11.5, weight: .semibold, relativeTo: .caption))
                .foregroundStyle(Theme.textFaint)
            ForEach(works) { work in
                NavigationLink(value: BotPage.workItem(work.id)) {
                    HStack(spacing: 8) {
                        HistoryWorkGlyph(work: work)
                            .frame(width: 16)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(singleLine(work.title))
                                .font(Theme.sans(13, weight: .medium, relativeTo: .footnote))
                                .foregroundStyle(Theme.text)
                                .lineLimit(1)
                            Text(workKindCue(work))
                                .font(Theme.sans(11, relativeTo: .caption2))
                                .foregroundStyle(Theme.textMuted)
                                .lineLimit(1)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        Text(work.statusWord.text)
                            .font(Theme.sans(11.5, relativeTo: .caption))
                            .foregroundStyle(Theme.textMuted)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.textFaint)
                    }
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("topic-executed-work-\(work.id)")
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func load(_ segment: BotSegment?) async {
        guard store == nil else { return }
        let chatId = segment?.chatId ?? Topics.doc(of: segmentId)
        if let demo = model.demo {
            let demoStore = demo.sessionStore(for: chatId)
            let entries = demoStore.fedEntries
            let shown = segment?.range.map { Topics.rangeEntries(entries, from: $0.from, to: $0.to) } ?? entries
            let fed = SessionStore(chatId: chatId, config: DemoDataset.dummyConfig, offline: true)
            fed.setEntries(shown)
            store = fed
            return
        }
        guard let config = model.config else {
            failure = "Sign in to read earlier topics."
            return
        }
        // An encrypted topic is pulled from its e2e1 room with its keys.
        let cache = config.e2e?.cache
        let choice = E2ERoomChoice.of(e2e: model.chat(id: chatId)?.e2e, stubbed: false) { e2e in
            cache?.keys(kind: "chats", id: chatId, e2e: e2e) ?? .none
        }
        switch await TopicDocLoader.entries(chatId: chatId, config: config, choice: choice) {
        case .success(let entries):
            let shown = segment?.range.map { Topics.rangeEntries(entries, from: $0.from, to: $0.to) } ?? entries
            let fed = SessionStore(chatId: chatId, config: config, offline: true)
            fed.setEntries(shown)
            store = fed
        case .failure(.locked):
            failure = EncryptionText.locked
        case .failure:
            failure = "The earlier topic loads once this iPhone is online."
        }
    }
}

/// The draft a workspace chat's composer holds, by workspace, so a rollover
/// (`Bot.chatId` moving to a new topic, which gives the chat a new screen)
/// hands it to the new topic's composer instead of losing it.
@MainActor
final class TopicDraftCarry {
    static let shared = TopicDraftCarry()

    private var drafts: [String: (chatId: String, text: String)] = [:]

    /// What `chatId`'s composer holds now (empty clears it).
    func note(botId: String, chatId: String, text: String) {
        if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            if drafts[botId]?.chatId == chatId { drafts[botId] = nil }
        } else {
            drafts[botId] = (chatId, text)
        }
    }

    /// The draft typed in `from` before the workspace moved on, taken once.
    func take(botId: String, from chatId: String) -> String? {
        guard let draft = drafts[botId], draft.chatId == chatId else { return nil }
        drafts[botId] = nil
        return draft.text
    }
}
