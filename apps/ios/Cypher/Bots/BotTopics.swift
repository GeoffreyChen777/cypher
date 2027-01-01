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
import os

enum TopicLimits {
    static let titleMax = 120
    static let summaryMax = 1_500
    static let decisionTextMax = 300
    static let decisionWordsMax = 200
    /// Parallel topics stay open by default (`0` = Off) so stepping away never
    /// silently archives an in-progress topic.
    static let defaultIdleMinutes = 0
    /// Columns per line of a card's abstract on a wide card: 46 CJK
    /// characters, 92 Latin ones (bot_topics.rs `TOPIC_ABSTRACT_COLS`). Not
    /// a limit of the rule: a card passes the columns its own width holds
    /// (`abstractCols(width:fontPx:)`), and a phone's holds about half.
    static let abstractCols = 92
    /// The lines of its abstract a resting card draws.
    static let abstractLines = 2

    /// The columns one line of `width` holds, drawn in `fontPx` text
    /// (bot_topics.rs `topic_abstract_cols`): a column is half an em — what
    /// a Latin character averages, and exactly half of a CJK or full-width
    /// one — so `floor(2 × width ÷ font)`. 0 for a width or a size that is
    /// not a positive, finite number.
    static func abstractCols(width: Double, fontPx: Double) -> Int {
        guard width.isFinite, fontPx.isFinite, width > 0, fontPx > 0 else { return 0 }
        let cols = (2 * width / fontPx).rounded(.down)
        return cols <= 0 ? 0 : Int(min(cols, Double(UInt32.max)))
    }
    /// The workspace settings' "Auto-archive idle topics" choices, minutes
    /// (0 = Off, default).
    static let idleChoices: [(minutes: Int, label: String)] = [
        (0, "Off"), (4_320, "3 d"), (10_080, "7 d"), (20_160, "14 d"),
    ]

    /// Human label for a saved `idleMinutes` value, including legacy custom
    /// values (e.g. `360 -> "6 h"`) not present in `idleChoices`.
    static func formatIdleChoice(_ minutes: Int) -> String {
        if minutes <= 0 { return "Off" }
        if minutes >= 2_880, minutes.isMultiple(of: 1_440) { return "\(minutes / 1_440) d" }
        if minutes.isMultiple(of: 60) { return "\(minutes / 60) h" }
        return "\(minutes) m"
    }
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
    case first, idle, size, owner, migration, hostTransfer, unknown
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
    /// Its close pass: the pass's chat while one runs (empty between
    /// attempts) and how many attempts it has had.
    var pass: TopicPass?
    var prev: String?
    var next: String?
    /// Linked worktree path created by the host when this topic's direct
    /// project work needed isolation from another open topic writing to the
    /// same checkout. Host-written only.
    var worktreePath: String?

    /// A range of a legacy doc rather than a whole doc.
    var isRange: Bool { range != nil || id != chatId }

    /// bot_topics.rs `card_title`: the title, else "Topic N".
    var cardTitle: String {
        let trimmed = title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? "Topic \(seq)" : trimmed
    }

    /// Its close pass is queued or running.
    var summarizing: Bool { summaryState == .pending || summaryState == .running }

    /// What its card shows in place of a summary it doesn't have yet
    /// (bot_topics.rs `topic_summary_note`, on the vector's `summaryNote`):
    /// "Summarizing…" while a close pass is queued or running, that the host
    /// will try again between a failed pass and the next attempt, nothing
    /// once it has a summary or no pass is coming.
    var summaryNote: String? {
        if let summary, !summary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return nil }
        switch summaryState {
        case .running: return Self.summarizingNote
        case .pending:
            if let pass, pass.attempts > 0, pass.chatId.isEmpty { return Self.retryingNote }
            return Self.summarizingNote
        default: return nil
        }
    }

    /// bot_topics.rs `TOPIC_SUMMARIZING`.
    static let summarizingNote = "Summarizing\u{2026}"
    /// bot_topics.rs `TOPIC_SUMMARY_RETRYING`.
    static let retryingNote = "Summary didn\u{2019}t finish \u{b7} trying again later"
}

/// A topic's close pass (bot_topics.rs `TopicPass`).
struct TopicPass: Codable, Hashable, Sendable {
    var chatId: String
    var at: Int64
    var attempts: Int
}

extension BotSegment {
    private enum CodingKeys: String, CodingKey {
        case id, botId, chatId, seq, state, reason, openedAt, closedAt, range, firstAt, lastAt
        case entries, ownerMessages, bytes, title, summary, summaryState, pass, prev, next, worktreePath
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
        // A pass this build can't read is no pass: the note falls back to
        // what the state says.
        pass = try? c.decodeIfPresent(TopicPass.self, forKey: .pass)
        prev = try c.decodeIfPresent(String.self, forKey: .prev)
        next = try c.decodeIfPresent(String.self, forKey: .next)
        worktreePath = try c.decodeIfPresent(String.self, forKey: .worktreePath)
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

    /// bot_topics.rs `topic_card_decisions`: the decisions a topic's card
    /// stands for — `segmentId`'s active ones, oldest first, ties by id. The
    /// whole list: the open card lists every one, a resting card counts them.
    static func cardDecisions(
        _ decisions: [TopicDecision], of botId: String, segmentId: String
    ) -> [TopicDecision] {
        decisions.filter { $0.botId == botId && $0.segmentId == segmentId && $0.isActive }
            .sorted { $0.at != $1.at ? $0.at < $1.at : $0.id < $1.id }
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
    case .hostTransfer: return "moved to a new host"
    case .first, .unknown: return nil
    }
}

/// A card's size: "120 messages", "1 message"; nil when the row counts none.
func topicMessagesLabel(_ entries: Int) -> String? {
    entries > 0 ? (entries == 1 ? "1 message" : "\(entries) messages") : nil
}

/// A card's count of its decisions: "1 decision", "3 decisions".
func topicDecisionsLabel(_ count: Int) -> String {
    count == 1 ? "1 decision" : "\(count) decisions"
}

// MARK: - The quiet card

// bot_topics.rs' "quiet card" rules, pinned by workspace-topics-v1.json's
// `cardDate`, `abstractCols`, `summaryAbstract`, `cardDetail` and
// `cardDecisions`: a folded card rests on its title, one date, an abstract
// that ends at a sentence, and one faint line counting the owner's decisions
// (TopicPlain.swift). The decisions, the topic's size and its time range
// belong to the expanded card.

/// The private helpers of bot_topics.rs' `topic_summary_abstract`, over
/// Unicode scalars rather than Swift `Character`s so that a column and a
/// cut land exactly where the engine's `char` loop puts them.
enum TopicAbstract {
    /// bot_topics.rs `TOPIC_ABSTRACT_ELLIPSIS_COLS`: the columns an
    /// abstract cut mid-sentence keeps free for the '…' it ends in.
    static let ellipsisCols = 2
    /// `is_sentence_end`: a sentence ends here (ASCII and CJK both, the
    /// full-width full stop among them).
    static let sentenceEnds = Set(".!?。．！？；…".unicodeScalars)
    /// `is_closer`: a quote or bracket that stays with the sentence it closes.
    static let closers = Set("\"')]”’）】」』》〉".unicodeScalars)
    /// `is_trailing`: punctuation that never starts a line, so a cut may not
    /// fall before it.
    static let trailing = sentenceEnds.union(closers).union(",:;，、：·".unicodeScalars)

    /// `is_wide`: a character drawn twice as wide as Latin — CJK
    /// (ideographs, kana, hangul, their punctuation), the full-width forms,
    /// and emoji.
    static func isWide(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0x1100...0x115F, 0x2E80...0x303E, 0x3041...0x33FF, 0x3400...0x4DBF, 0x4E00...0x9FFF,
            0xA000...0xA4CF, 0xAC00...0xD7A3, 0xF900...0xFAFF, 0xFE30...0xFE4F, 0xFF01...0xFF60,
            0xFFE0...0xFFE6, 0x1F300...0x1FAFF, 0x20000...0x3FFFD:
            return true
        default:
            return false
        }
    }

    /// `char_cols`: the columns `c` is taken to draw in.
    static func columns(_ c: Unicode.Scalar) -> Int { isWide(c) ? 2 : 1 }

    static func isSpace(_ c: Unicode.Scalar) -> Bool { c.properties.isWhitespace }

    /// `one_paragraph`: every whitespace run (the blank lines between a
    /// summary's bullets included) becomes one space and the ends are
    /// trimmed. Nothing else is touched: this text is shown.
    static func oneParagraph(_ summary: String) -> String {
        oneParagraphScalars(summary.unicodeScalars)
    }

    static func oneParagraphScalars<S: BidirectionalCollection>(_ scalars: S) -> String
    where S.Element == Unicode.Scalar {
        guard let start = scalars.firstIndex(where: { !isSpace($0) }),
            let lastNonSpace = scalars.lastIndex(where: { !isSpace($0) })
        else {
            return ""
        }
        var out = String.UnicodeScalarView()
        out.reserveCapacity(scalars.distance(from: start, to: lastNonSpace) + 1)
        var lastWasSpace = false
        var idx = start
        while true {
            let c = scalars[idx]
            if isSpace(c) {
                if !lastWasSpace {
                    out.append(" ")
                    lastWasSpace = true
                }
            } else {
                out.append(c)
                lastWasSpace = false
            }
            if idx == lastNonSpace { break }
            scalars.formIndex(after: &idx)
        }
        return String(out)
    }
}

/// Whether an abstract already ends on a sentence of its own: one of the
/// sentence marks (`.!?` or `．。！？；…`), under any closing quote or bracket
/// it took with it (bot_topics.rs `topic_abstract_ends_sentence`). A cut
/// abstract gets its '…' only when this is false, so that a cut at a
/// sentence boundary reads "…for the class." and not "…for the class.…".
func topicAbstractEndsSentence(_ text: String) -> Bool {
    text.unicodeScalars.last { !TopicAbstract.closers.contains($0) }
        .map { TopicAbstract.sentenceEnds.contains($0) } ?? false
}

/// A topic's summary as a card's abstract, and whether anything was cut
/// (bot_topics.rs `topic_summary_abstract`).
///
/// The summary is read as one paragraph and measured in columns — `cols` of
/// them per line, `lines` lines, a CJK or full-width character costing two
/// and every other one — and the abstract is the longest run of whole
/// sentences that fits that budget. A sentence ends at `.!?` or `。．！？；…`,
/// taking any closing quote or bracket with it; an ASCII end also needs a
/// space or the end of the text after it and a closed word of two
/// characters or more with no further '.', so "0.4.11" and "e.g." are not
/// sentence ends.
///
/// `cols` is what the card drawing it really has per line
/// (`TopicLimits.abstractCols(width:fontPx:)`): a phone's card holds about
/// half a wide one's, and passing the wide number there is what made a
/// phone cut the abstract a second time, mid-word.
///
/// When even the first sentence is longer than the budget, the abstract is
/// cut at the budget instead — never inside a Latin word (it falls back to
/// the last space), and never between a character and the punctuation that
/// trails it.
///
/// A cut abstract reports `true` and ends in '…', unless it already ends on
/// a sentence's own mark (`topicAbstractEndsSentence`), which no '…'
/// follows: `true` is the only honest answer to "was anything left out".
/// Nothing here measures layout: `topicFittedAbstract` checks the result
/// against the text as drawn, and the card still clamps under that.
/// Precomputed plain-text representation of a topic summary so
/// `topicFittedAbstract` runs `topicPlainParagraph` and scalar analysis ONCE
/// before its `columns -= 1` shrink loop rather than on every iteration.
private struct PreparedTopicAbstract {
    let text: String
    let chars: [Unicode.Scalar]
    let charWidths: [Int]
    /// Indices `last` (inclusive) of every valid sentence ending in `chars`,
    /// in strictly increasing order.
    let sentenceEndIndices: [Int]
    /// Whether `chars[n + 1]` is trailing punctuation that may not start a line.
    let nextTrails: [Bool]

    init(_ summary: String?) {
        let plain = topicPlainParagraph(summary ?? "")
        self.text = plain
        guard !plain.isEmpty else {
            self.chars = []
            self.charWidths = []
            self.sentenceEndIndices = []
            self.nextTrails = []
            return
        }
        let chars = Array(plain.unicodeScalars)
        self.chars = chars
        self.charWidths = chars.map(TopicAbstract.columns)

        func char(_ n: Int) -> Unicode.Scalar? { chars.indices.contains(n) ? chars[n] : nil }

        var ends: [Int] = []
        for n in chars.indices where TopicAbstract.sentenceEnds.contains(chars[n]) {
            var last = n
            while let next = char(last + 1), TopicAbstract.closers.contains(next) { last += 1 }
            if chars[n].isASCII {
                if let after = char(last + 1), !TopicAbstract.isSpace(after) { continue }
                var letters = 0
                var dots = 0
                var back = n - 1
                while let c = char(back), !TopicAbstract.isSpace(c) {
                    letters += 1
                    if c == "." { dots += 1 }
                    back -= 1
                }
                if letters < 2 || dots > 0 { continue }
            }
            ends.append(last)
        }
        self.sentenceEndIndices = ends

        var trails: [Bool] = []
        trails.reserveCapacity(chars.count)
        for n in chars.indices {
            trails.append(char(n + 1).map { TopicAbstract.trailing.contains($0) } ?? false)
        }
        self.nextTrails = trails
    }

    func abstract(lines: Int, cols perLine: Int) -> (text: String, cut: Bool) {
        if text.isEmpty { return ("", false) }
        let perLine = max(perLine, 0)
        let (product, overflow) = max(lines, 0).multipliedReportingOverflow(by: perLine)
        let fits = overflow ? Int.max : product
        if fits == 0 { return ("", true) }
        // Where each character ends, in columns counted line after line
        // (bot_topics.rs): a CJK cell never straddles a line's end, so one that
        // doesn't fit what is left of a line starts the next, and the column it
        // leaves counts as used. Stop scanning once the budget is exceeded: no
        // later character can fall inside `budget` or `cutBudget`.
        var cols: [Int] = []
        cols.reserveCapacity(min(chars.count, fits < Int.max ? fits + 1 : Int.max))
        var line = 0
        var x = 0
        var exceeded = false
        for width in charWidths {
            if x > 0 && width > perLine - x {
                line += 1
                x = 0
            }
            x += width
            let (start, over) = line.multipliedReportingOverflow(by: perLine)
            let (sum, sumOver) = start.addingReportingOverflow(x)
            let col = (over || sumOver) ? Int.max : sum
            cols.append(col)
            if col > fits {
                exceeded = true
                break
            }
        }
        if !exceeded { return (text, false) }
        let budget = fits
        // A text cut mid-sentence keeps room for its '…', a cell wide in a CJK
        // font (bot_topics.rs `TOPIC_ABSTRACT_ELLIPSIS_COLS`); whole sentences
        // end on their own mark.
        let cutBudget = max(0, fits - TopicAbstract.ellipsisCols)
        // Where whole sentences end: the sentence end plus the closers it takes.
        var sentence: Int?
        for last in sentenceEndIndices {
            guard last < cols.count, cols[last] <= budget else { break }
            sentence = last + 1
        }
        // Failing that, the last character inside the budget that doesn't leave
        // the punctuation trailing it behind, and the last space before it.
        var cut: Int?
        var space: Int?
        for n in cols.indices {
            if cols[n] > cutBudget { break }
            if chars[n] == " " { space = n }
            if !nextTrails[n] { cut = n + 1 }
        }
        let end: Int
        if let sentence {
            end = sentence
        } else if let cut {
            // A Latin word is never cut in half.
            let midWord =
                (chars.indices.contains(cut) ? chars[cut] : nil).map {
                    !TopicAbstract.isSpace($0) && !TopicAbstract.isWide($0) && !TopicAbstract.isSpace(chars[cut - 1])
                } ?? false
            end = midWord ? (space ?? cut) : cut
        } else {
            return ("", true)
        }
        var kept = Array(chars[0..<end])
        while let last = kept.last, TopicAbstract.isSpace(last) { kept.removeLast() }
        let out = String(String.UnicodeScalarView(kept))
        return (topicAbstractEndsSentence(out) ? out : out + "…", true)
    }
}

func topicSummaryAbstract(_ summary: String?, lines: Int, cols perLine: Int) -> (text: String, cut: Bool) {
    PreparedTopicAbstract(summary).abstract(lines: lines, cols: perLine)
}

/// The abstract a card draws: `topicSummaryAbstract` at the card's own
/// columns, checked against the text as it is really drawn.
///
/// `cols` estimates a proportional font (half an em a column) and knows
/// nothing of where a line wraps, so now and then the rule's text needs a
/// line more than the card has — and the card's line clamp would then cut it
/// a second time, mid-word, which is exactly what the rule is there to
/// prevent. So `fits` is asked whether the text takes no more than `lines`
/// lines as drawn (the card measures it in its own font and width), and
/// while it does not the rule is run again on fewer columns: the text is
/// always one the rule ended, at a sentence or with its own '…'.
///
/// When nothing the rule can make fits (a card a few points wide), the
/// estimate's text is returned as it was: the clamp is the net under it.
func topicFittedAbstract(
    _ summary: String?, lines: Int, cols: Int, fits: (String) -> Bool
) -> (text: String, cut: Bool) {
    let prepared = PreparedTopicAbstract(summary)
    let first = prepared.abstract(lines: lines, cols: cols)
    var tried = first
    var columns = cols
    while !tried.text.isEmpty {
        if fits(tried.text) { return tried }
        // Fewer columns until the rule ends the text somewhere earlier:
        // only a text that changed is worth measuring again.
        var next = tried
        while columns > 0, next.text == tried.text {
            columns -= 1
            next = prepared.abstract(lines: lines, cols: columns)
        }
        tried = next
    }
    return first
}

/// The forensic line of an expanded card, in `zone`: "14 messages ·
/// 23:20–23:40 · 1 decision" (bot_topics.rs `topic_card_detail`). Each part
/// is left out when the row doesn't have it, so an empty row says nothing.
/// `decisions` is the count of `Topics.cardDecisions`: a `botSegments` row
/// doesn't hold one, so the caller passes it.
func topicCardDetail(_ segment: BotSegment, decisions: Int, zone: TimeZone = .current) -> String {
    var parts: [String] = []
    if let size = topicMessagesLabel(segment.entries) { parts.append(size) }
    let times = TopicDates.cardTimes(first: segment.firstAt, last: segment.lastAt, zone: zone)
    if !times.isEmpty { parts.append(times) }
    if decisions > 0 { parts.append(topicDecisionsLabel(decisions)) }
    return parts.joined(separator: " · ")
}

enum TopicDates {
    private struct FormatterKey: Hashable {
        let format: String
        let timeZone: TimeZone
    }

    /// Guarded strictly by `cache`; no `DateFormatter` reference ever escapes
    /// the lock so concurrent callers never race on ICU formatter state.
    private struct CacheState: @unchecked Sendable {
        var formatters: [FormatterKey: DateFormatter] = [:]
        var calendars: [TimeZone: Calendar] = [:]

        mutating func formatter(_ format: String, _ zone: TimeZone) -> DateFormatter {
            let key = FormatterKey(format: format, timeZone: zone)
            if let cached = formatters[key] {
                return cached
            }
            if formatters.count >= 64 {
                formatters.removeAll(keepingCapacity: true)
            }
            let f = DateFormatter()
            f.locale = Locale(identifier: "en_US_POSIX")
            f.timeZone = zone
            f.dateFormat = format
            formatters[key] = f
            return f
        }

        mutating func calendar(_ zone: TimeZone) -> Calendar {
            if let cached = calendars[zone] {
                return cached
            }
            if calendars.count >= 32 {
                calendars.removeAll(keepingCapacity: true)
            }
            var calendar = Calendar(identifier: .gregorian)
            calendar.timeZone = zone
            calendars[zone] = calendar
            return calendar
        }
    }

    private static let cache = OSAllocatedUnfairLock(initialState: CacheState())

    /// "27 Nov 08:40–22:05" within a day, "26–27 Nov" within a month,
    /// "30 Nov – 2 Dec" across months, "27 Nov 08:40" for one time.
    static func span(first: Int64, last: Int64?, zone: TimeZone = .current) -> String {
        let from = Date(timeIntervalSince1970: Double(first) / 1000)
        return cache.withLock { state in
            let dayTime = state.formatter("d MMM HH:mm", zone)
            guard let last, last > first else { return dayTime.string(from: from) }
            let to = Date(timeIntervalSince1970: Double(last) / 1000)
            let calendar = state.calendar(zone)
            if calendar.isDate(from, inSameDayAs: to) {
                return "\(dayTime.string(from: from))–\(state.formatter("HH:mm", zone).string(from: to))"
            }
            let month = state.formatter("yyyy-MM", zone)
            if month.string(from: from) == month.string(from: to) {
                let startDay = state.formatter("d", zone).string(from: from)
                let endDayMonth = state.formatter("d MMM", zone).string(from: to)
                return "\(startDay)–\(endDayMonth)"
            }
            let day = state.formatter("d MMM", zone)
            return "\(day.string(from: from)) – \(day.string(from: to))"
        }
    }

    /// "New topic · Thu 28 Nov, 09:12".
    static func divider(at: Int64, zone: TimeZone = .current) -> String {
        guard at > 0 else { return "New topic" }
        let date = Date(timeIntervalSince1970: Double(at) / 1000)
        return cache.withLock { state in
            "New topic · \(state.formatter("EEE d MMM, HH:mm", zone).string(from: date))"
        }
    }

    /// This phone's clock, epoch ms: what a card's date is read against.
    static var now: Int64 { Int64(Date().timeIntervalSince1970 * 1000) }

    /// The Gregorian year of `ms` in `zone`, reusing the cached calendar.
    static func year(of ms: Int64, zone: TimeZone = .current) -> Int {
        let date = Date(timeIntervalSince1970: Double(ms) / 1000)
        return cache.withLock { state in
            state.calendar(zone).component(.year, from: date)
        }
    }

    /// A card's one date, in `zone`: "5 Dec", and "5 Dec 2025" when its year
    /// is not the year `now` falls in (bot_topics.rs `topic_card_date`).
    /// Empty for no time. `now` is the clock of the client drawing the card,
    /// so that a card drawn on New Year's Day starts naming the year.
    static func card(at: Int64, now: Int64, zone: TimeZone = .current) -> String {
        guard at > 0 else { return "" }
        let date = Date(timeIntervalSince1970: Double(at) / 1000)
        let nowDate = Date(timeIntervalSince1970: Double(now) / 1000)
        return cache.withLock { state in
            let year = state.formatter("yyyy", zone)
            let sameYear = year.string(from: date) == year.string(from: nowDate)
            return state.formatter(sameYear ? "d MMM" : "d MMM yyyy", zone).string(from: date)
        }
    }

    /// A card's times, in `zone`: "23:20–23:40" within a local day, one time
    /// when that is all the row has, and `span`'s form across days
    /// (bot_topics.rs `topic_card_times`). Empty with no first entry time.
    static func cardTimes(first: Int64?, last: Int64?, zone: TimeZone = .current) -> String {
        guard let first, first > 0 else { return "" }
        let from = Date(timeIntervalSince1970: Double(first) / 1000)
        guard let last, last > first else {
            return cache.withLock { state in
                state.formatter("HH:mm", zone).string(from: from)
            }
        }
        let to = Date(timeIntervalSince1970: Double(last) / 1000)
        let sameDayResult: String? = cache.withLock { state in
            let calendar = state.calendar(zone)
            guard calendar.isDate(from, inSameDayAs: to) else { return nil }
            let clock = state.formatter("HH:mm", zone)
            return "\(clock.string(from: from))–\(clock.string(from: to))"
        }
        if let sameDayResult {
            return sameDayResult
        }
        return span(first: first, last: last, zone: zone)
    }
}

/// An earlier topic's card, as drawn: at rest its date and title, two lines
/// of its summary and the owner's decisions themselves; expanded, the whole
/// summary, each decision's words and the forensic detail line.
struct TopicCardModel: Hashable, Identifiable, Sendable {
    var segment: BotSegment
    /// The topic's span, as the history search lists it.
    var when: String
    /// "120 messages".
    var size: String?
    /// The card's one date: "5 Dec", "5 Dec 2025" in another year.
    var date: String
    /// "14 messages · 23:20–23:40 · 1 decision": the expanded card's line.
    var detail: String
    /// The topic's active decisions, oldest first — all of them.
    var decisionRows: [TopicDecision]
    /// Non-empty trimmed summary, computed once on init.
    var summary: String?
    /// Whether the card's own text reads as Chinese (`topicTextIsChinese` of
    /// its title, summary and decisions), computed once on init.
    var chinese: Bool
    /// A resting card's last line: "5 decisions · open to read", "5 项决定 ·
    /// 展开查看"; nil with no decisions (bot_topics.rs `topic_card_count_line`).
    /// The decisions themselves are the open card's.
    var countLine: String?

    var id: String { segment.id }
    var title: String { segment.cardTitle }
    var summarizing: Bool { segment.summarizing }
    /// What it says in place of a summary it doesn't have yet.
    var summaryNote: String? { segment.summaryNote }
    var fallback: Bool { segment.summaryState == .fallback }
    /// How many decisions the topic stands for.
    var decisions: Int { decisionRows.count }

    /// The summary as the resting card's abstract, on a card whose lines
    /// hold `cols` columns (`TopicLimits.abstractCols(width:fontPx:)`), and
    /// whether it leaves anything out — `topicSummaryAbstract`, which ends
    /// it at a whole sentence. Empty with no summary.
    func abstract(cols: Int, lines: Int = TopicLimits.abstractLines) -> (text: String, cut: Bool) {
        topicSummaryAbstract(summary, lines: lines, cols: cols)
    }

    /// The same, checked against the text as drawn (`topicFittedAbstract`):
    /// `fits` says whether a text takes no more than `lines` lines on the
    /// card.
    func abstract(
        cols: Int, lines: Int = TopicLimits.abstractLines, fits: (String) -> Bool
    ) -> (text: String, cut: Bool) {
        topicFittedAbstract(summary, lines: lines, cols: cols, fits: fits)
    }

    init(
        _ segment: BotSegment, decisions: [TopicDecision], now: Int64 = TopicDates.now,
        zone: TimeZone = .current
    ) {
        let filtered = Topics.cardDecisions(decisions, of: segment.botId, segmentId: segment.id)
        self.init(segment, cardDecisions: filtered, now: now, zone: zone)
    }

    /// Builds a card from decisions already filtered and ordered for
    /// `(segment.botId, segment.id)` (used by `Topics.lead` in O(S + D)).
    init(
        _ segment: BotSegment, cardDecisions: [TopicDecision], now: Int64 = TopicDates.now,
        zone: TimeZone = .current
    ) {
        self.segment = segment
        when = TopicDates.span(
            first: segment.firstAt ?? segment.openedAt, last: segment.lastAt ?? segment.closedAt, zone: zone)
        size = topicMessagesLabel(segment.entries)
        date = TopicDates.card(at: segment.firstAt ?? segment.openedAt, now: now, zone: zone)
        decisionRows = cardDecisions
        detail = topicCardDetail(segment, decisions: cardDecisions.count, zone: zone)
        summary = segment.summary.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        let all = ([segment.cardTitle, segment.summary ?? ""] + cardDecisions.map(\.shownText)).joined(separator: "\n")
        let isChinese = topicTextIsChinese(all)
        chinese = isChinese
        countLine = topicCardCountLine(cardDecisions.count, chinese: isChinese)
    }
}

/// The hairline before a topic.
struct TopicDividerModel: Hashable, Identifiable, Sendable {
    var segmentId: String
    var label: String
    var reason: String?
    /// The chat whose digest "What I was handed" shows; none for a legacy
    /// range.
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
    /// The timeline without its current transcript, as models (O(S + D)).
    /// `currentPost` is the current doc's opening post (time and reason),
    /// which names the last divider while its row is on its way.
    static func lead(
        botId: String, chatId: String, segments all: [BotSegment], decisions: [TopicDecision],
        currentPost: (at: Int64, reason: SegmentReason)? = nil, zone: TimeZone = .current,
        now: Int64 = TopicDates.now
    ) -> [TopicLeadItem] {
        let mine = segments(all, of: botId)
        let cards = mine.filter { $0.state != .open && $0.id != chatId }
        guard !cards.isEmpty else { return [] }

        var indexById: [String: Int] = Dictionary(minimumCapacity: mine.count)
        for (index, segment) in mine.enumerated() where indexById[segment.id] == nil {
            indexById[segment.id] = index
        }
        let fallbackPrevious = mine.last { $0.id != chatId }
        func previous(_ id: String) -> BotSegment? {
            if let index = indexById[id] {
                return index > 0 ? mine[index - 1] : nil
            }
            return fallbackPrevious
        }

        var decisionsBySegment: [String: [TopicDecision]] = [:]
        for decision in decisions where decision.botId == botId && decision.isActive {
            decisionsBySegment[decision.segmentId, default: []].append(decision)
        }
        for key in decisionsBySegment.keys {
            decisionsBySegment[key]?.sort { $0.at != $1.at ? $0.at < $1.at : $0.id < $1.id }
        }

        var items: [TopicLeadItem] = []
        items.reserveCapacity(cards.count * 2)
        for (index, card) in cards.enumerated() {
            if index > 0 {
                items.append(
                    .divider(
                        makeDivider(
                            id: card.id, botId: botId, row: card, previous: previous(card.id),
                            currentPost: nil, zone: zone)))
            }
            let cardDecisions = decisionsBySegment[card.id] ?? []
            items.append(.card(TopicCardModel(card, cardDecisions: cardDecisions, now: now, zone: zone)))
        }
        let currentRow = indexById[chatId].map { mine[$0] }
        items.append(
            .divider(
                makeDivider(
                    id: chatId, botId: botId, row: currentRow, previous: previous(chatId),
                    currentPost: currentPost, zone: zone)))
        return items
    }

    /// Builds only the archived card+divider prefix shared by every open topic
    /// of `botId` (`state != .open`), along with the indexed `mine` list so
    /// switching between open parallel topics appends only the single trailing
    /// divider in O(1).
    static func archivedLeadPrefix(
        botId: String, segments all: [BotSegment], decisions: [TopicDecision],
        zone: TimeZone = .current, now: Int64 = TopicDates.now
    ) -> (mine: [BotSegment], indexById: [String: Int], archivedIds: Set<String>, items: [TopicLeadItem]) {
        let mine = segments(all, of: botId)
        let cards = mine.filter { $0.state != .open }
        guard !cards.isEmpty else { return (mine, [:], [], []) }

        var indexById: [String: Int] = Dictionary(minimumCapacity: mine.count)
        for (index, segment) in mine.enumerated() where indexById[segment.id] == nil {
            indexById[segment.id] = index
        }
        var decisionsBySegment: [String: [TopicDecision]] = [:]
        for decision in decisions where decision.botId == botId && decision.isActive {
            decisionsBySegment[decision.segmentId, default: []].append(decision)
        }
        for key in decisionsBySegment.keys {
            decisionsBySegment[key]?.sort { $0.at != $1.at ? $0.at < $1.at : $0.id < $1.id }
        }

        var items: [TopicLeadItem] = []
        items.reserveCapacity(cards.count * 2)
        var archivedIds: Set<String> = Set(minimumCapacity: cards.count)
        for (index, card) in cards.enumerated() {
            archivedIds.insert(card.id)
            if index > 0 {
                let prev = indexById[card.id].flatMap { $0 > 0 ? mine[$0 - 1] : nil }
                items.append(
                    .divider(
                        makeDivider(
                            id: card.id, botId: botId, row: card, previous: prev,
                            currentPost: nil, zone: zone)))
            }
            let cardDecisions = decisionsBySegment[card.id] ?? []
            items.append(.card(TopicCardModel(card, cardDecisions: cardDecisions, now: now, zone: zone)))
        }
        return (mine, indexById, archivedIds, items)
    }

    static func trailingDivider(
        botId: String, chatId: String, mine: [BotSegment], indexById: [String: Int],
        currentPost: (at: Int64, reason: SegmentReason)?, zone: TimeZone = .current
    ) -> TopicDividerModel {
        let currentIndex = indexById[chatId] ?? mine.firstIndex { $0.chatId == chatId }
        let currentRow = currentIndex.map { mine[$0] }
        let prev: BotSegment? =
            if let prevId = currentRow?.prev, let prevIndex = indexById[prevId] {
                mine[prevIndex]
            } else if let index = currentIndex {
                index > 0 ? mine[index - 1] : nil
            } else {
                mine.last { $0.id != chatId && $0.chatId != chatId }
            }
        return makeDivider(
            id: currentRow?.id ?? chatId, botId: botId, row: currentRow, previous: prev,
            currentPost: currentPost, zone: zone)
    }

    /// Single divider for the live transcript of `chatId` when `botId` has at
    /// least one other topic (archived or sibling open topic). Returns `nil`
    /// for a workspace's first/only topic. Never emits historical topic cards.
    static func currentDivider(
        botId: String, chatId: String, mine: [BotSegment], indexById: [String: Int],
        currentPost: (at: Int64, reason: SegmentReason)? = nil, zone: TimeZone = .current
    ) -> TopicDividerModel? {
        guard mine.contains(where: { $0.chatId != chatId && $0.id != chatId }) else {
            return nil
        }
        return trailingDivider(
            botId: botId, chatId: chatId, mine: mine, indexById: indexById,
            currentPost: currentPost, zone: zone)
    }

    /// Convenience overload indexing `segments` on demand.
    static func currentDivider(
        botId: String, chatId: String, segments all: [BotSegment],
        currentPost: (at: Int64, reason: SegmentReason)? = nil, zone: TimeZone = .current
    ) -> TopicDividerModel? {
        let mine = segments(all, of: botId)
        var indexById: [String: Int] = Dictionary(minimumCapacity: mine.count)
        for (index, segment) in mine.enumerated() where indexById[segment.id] == nil {
            indexById[segment.id] = index
        }
        return currentDivider(
            botId: botId, chatId: chatId, mine: mine, indexById: indexById,
            currentPost: currentPost, zone: zone)
    }

    private static func makeDivider(
        id: String, botId: String, row: BotSegment?, previous: BotSegment?,
        currentPost: (at: Int64, reason: SegmentReason)?, zone: TimeZone
    ) -> TopicDividerModel {
        var at: Int64 = 0
        var reason: String?
        if let row {
            at = row.openedAt
            reason = topicDividerReason(row, previous: previous)
        } else if let currentPost {
            at = currentPost.at
            let standIn = BotSegment(
                id: id, botId: botId, chatId: id, seq: 0, reason: currentPost.reason,
                openedAt: currentPost.at)
            reason = topicDividerReason(standIn, previous: previous)
        }
        let digest: String? = row.map { $0.isRange ? nil : $0.chatId } ?? id
        return TopicDividerModel(
            segmentId: id, label: TopicDates.divider(at: at, zone: zone), reason: reason,
            digestChatId: digest)
    }

    /// The current doc's opening post: its time and reason.
    static func openingPost(_ entries: [MessageEntry], chatId: String) -> (at: Int64, reason: SegmentReason)? {
        openingPostDetail(entries, chatId: chatId).map { ($0.at, $0.reason) }
    }

    /// The current doc's opening post: its time, why it started, and its
    /// optional previous segment id.
    static func openingPostDetail(
        _ entries: [MessageEntry], chatId: String
    ) -> (at: Int64, reason: SegmentReason, prevSegmentId: String?)? {
        for entry in entries.prefix(4) {
            for part in entry.parts {
                if case .post(_, _, .topic(let segmentId, let prevSegmentId, let reason)) = part,
                    segmentId == chatId
                {
                    return (entry.createdAt, reason, prevSegmentId)
                }
            }
        }
        return nil
    }

    /// Whether `entry` contains only hidden topic-opening post(s)
    /// (`BotPost.topic`), which render no visible rows in the transcript.
    static func isTopicOpeningOnlyEntry(_ entry: MessageEntry) -> Bool {
        guard !entry.parts.isEmpty else { return false }
        return entry.parts.allSatisfy { part in
            if case .post(_, _, .topic) = part { return true }
            return false
        }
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
