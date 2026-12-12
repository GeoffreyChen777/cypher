// The permission card (docs/design/permission-card.md): what the policy
// sends beside a permission prompt's unchanged question, and the one rule
// every iOS surface renders it by (§6.1). The payload is cypher-proto
// agent.rs `PermissionCard`; the rule is pinned by
// protocol/vectors/permission-card-v1.json `lines`, as the desktop's
// composer/question_card.rs is. The client holds no templates: it shows
// `text[lang]` (else English) and nothing else.

import SwiftUI

/// cypher-proto agent.rs `PermissionCard`. Strings, not enums, so a newer
/// category or mark reads as text. `text` is all a client renders; the other
/// fields are data (tests, accessibility, later features).
struct PermissionCard: Hashable, Codable {
    var version: Int
    /// `en` or `zh`: the language the owner writes in.
    var lang: String
    /// `leaves-machine`, `deletes-outside`, …
    var category: String
    /// The floor row that holds it: never approved automatically, the card's
    /// only warning tone.
    var floor: String?
    /// `asked`, `unavailable`, `paused`.
    var review: String?
    /// Why no reviewing model decided (`unavailable`): `none`, `auth`,
    /// `timeout`, `error`, `unreadable`.
    var reviewCause: String?
    var concern: String?
    var text: Texts
    var targets: [Target] = []
    var details: Details
    /// What the agent said it is for, verbatim.
    var purpose: String?
    var owner: Owner?
    /// The reviewing model's reason, verbatim.
    var judgeNote: String?
    var lasting: Lasting?

    struct Texts: Hashable, Codable {
        var en: CardText
        var zh: CardText?
    }

    /// One language's sections (docs/development/permission-card-2.md). With
    /// `heading` (the formal layout) `relation` holds the fixed fields, each
    /// row opening with its label segment, `why` the "Approval required"
    /// line, and the fold holds the body under `bodyLabel`, then `more`.
    /// Without it (an older Runtime) they are the earlier paragraphs.
    struct CardText: Hashable, Codable {
        var risk: String
        var title: [Segment]
        var why: [Segment]
        var relation: [[Segment]] = []
        var fold: [Segment]
        var heading: String?
        var bodyLabel: String?
        var more: [[Segment]] = []
    }

    /// A run of text: plain, code, a muted label, or a marked target in the
    /// details (`sensitive`, `outside-host`, …).
    struct Segment: Hashable, Codable {
        var text: String
        var code = false
        var label = false
        var mark: String?
    }

    struct Target: Hashable, Codable {
        var kind: String
        var value: String
        var mark: String?
    }

    /// The command, paths or input, marked; a write's diff.
    struct Details: Hashable, Codable {
        var body: [Segment]
        var change: String?
    }

    struct Owner: Hashable, Codable {
        var quote: String
        var source: String
        /// `covered`, `not-mentioned`, `unknown`.
        var match: String
    }

    struct Lasting: Hashable, Codable {
        var option: String
        var scope: String
        var patterns: [String] = []
    }

    /// The text shown: in the card's language, else English (agent.rs
    /// `shown_text`). `lang` overrides the card's own.
    func shown(lang: String? = nil) -> CardText {
        switch lang ?? self.lang {
        case "zh": return text.zh ?? text.en
        default: return text.en
        }
    }
}

// The fields serde fills in by default decode as missing too (agent.rs
// `#[serde(default)]`). In extensions, so the memberwise initialisers stay.

extension PermissionCard {
    private enum CodingKeys: String, CodingKey {
        case version, lang, category, floor, review, reviewCause, concern, text, targets, details, purpose, owner,
            judgeNote, lasting
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        version = try c.decode(Int.self, forKey: .version)
        lang = try c.decode(String.self, forKey: .lang)
        category = try c.decode(String.self, forKey: .category)
        floor = try c.decodeIfPresent(String.self, forKey: .floor)
        review = try c.decodeIfPresent(String.self, forKey: .review)
        reviewCause = try c.decodeIfPresent(String.self, forKey: .reviewCause)
        concern = try c.decodeIfPresent(String.self, forKey: .concern)
        text = try c.decode(Texts.self, forKey: .text)
        targets = try c.decodeIfPresent([Target].self, forKey: .targets) ?? []
        details = try c.decode(Details.self, forKey: .details)
        purpose = try c.decodeIfPresent(String.self, forKey: .purpose)
        owner = try c.decodeIfPresent(Owner.self, forKey: .owner)
        judgeNote = try c.decodeIfPresent(String.self, forKey: .judgeNote)
        lasting = try c.decodeIfPresent(Lasting.self, forKey: .lasting)
    }
}

extension PermissionCard.CardText {
    private enum CodingKeys: String, CodingKey {
        case risk, title, why, relation, fold, heading, bodyLabel, more
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        risk = try c.decode(String.self, forKey: .risk)
        title = try c.decode([PermissionCard.Segment].self, forKey: .title)
        why = try c.decode([PermissionCard.Segment].self, forKey: .why)
        relation = try c.decodeIfPresent([[PermissionCard.Segment]].self, forKey: .relation) ?? []
        fold = try c.decode([PermissionCard.Segment].self, forKey: .fold)
        heading = try c.decodeIfPresent(String.self, forKey: .heading)
        bodyLabel = try c.decodeIfPresent(String.self, forKey: .bodyLabel)
        more = try c.decodeIfPresent([[PermissionCard.Segment]].self, forKey: .more) ?? []
    }

    /// As agent.rs serialises it: the formal fields only when present.
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(risk, forKey: .risk)
        try c.encode(title, forKey: .title)
        try c.encode(why, forKey: .why)
        try c.encode(relation, forKey: .relation)
        try c.encode(fold, forKey: .fold)
        try c.encodeIfPresent(heading, forKey: .heading)
        try c.encodeIfPresent(bodyLabel, forKey: .bodyLabel)
        if !more.isEmpty { try c.encode(more, forKey: .more) }
    }
}

extension PermissionCard.Segment {
    private enum CodingKeys: String, CodingKey {
        case text, code, label, mark
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        text = try c.decode(String.self, forKey: .text)
        code = try c.decodeIfPresent(Bool.self, forKey: .code) ?? false
        label = try c.decodeIfPresent(Bool.self, forKey: .label) ?? false
        mark = try c.decodeIfPresent(String.self, forKey: .mark)
    }

    /// As agent.rs serialises it: the flags only when set.
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(text, forKey: .text)
        if code { try c.encode(true, forKey: .code) }
        if label { try c.encode(true, forKey: .label) }
        try c.encodeIfPresent(mark, forKey: .mark)
    }
}

extension PermissionCard.Lasting {
    private enum CodingKeys: String, CodingKey {
        case option, scope, patterns
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        option = try c.decode(String.self, forKey: .option)
        scope = try c.decode(String.self, forKey: .scope)
        patterns = try c.decodeIfPresent([String].self, forKey: .patterns) ?? []
    }
}

/// A card as every iOS surface shows it (design §6.1), pure: the composer's
/// `PermissionPanel` and the Needs you / Asking card draw these sections and
/// nothing else. `lines` flattens them the way the vectors write them.
struct PermissionCardModel: Equatable {
    enum Tone: String {
        /// Neutral ink: every card but a floor one.
        case neutral
        /// A floor row holds it: the dot and the label in the muted warning
        /// tone (and the header's shield).
        case warning
    }

    enum Style: Equatable {
        case plain
        /// The code face.
        case code
        /// Muted: whose words follow ("Why it asks: ", "Your request: ").
        case label
        /// A marked target in the details: the code wash, its kind read
        /// out.
        case mark(String)
    }

    struct Span: Equatable {
        var text: String
        var style: Style
    }

    /// The risk line: "● " and the category's label.
    let risk: String
    /// "Permission request", in the formal layout.
    let heading: String?
    let tone: Tone
    /// The consequence.
    let title: [Span]
    let why: [Span]
    /// The agent's purpose and the owner's words, a paragraph each; empty
    /// when neither was given.
    let relation: [[Span]]
    /// The disclosure's title: what it holds and what the kept option allows.
    let fold: [Span]
    /// The disclosure's body: the command, paths or input, marked.
    let details: [Span]
    /// A write's diff, as today's Change block.
    let change: String?
    /// The label over the details, in the formal layout ("Command", "Path").
    let bodyLabel: String?
    /// Rows inside the fold after the details (formal layout).
    let more: [[Span]]

    init(_ card: PermissionCard, lang: String? = nil) {
        let text = card.shown(lang: lang)
        risk = "● " + text.risk
        heading = text.heading
        bodyLabel = text.bodyLabel
        more = text.more.map { $0.map(Self.span) }.filter { !$0.isEmpty }
        tone = card.floor == nil ? .neutral : .warning
        title = text.title.map(Self.span)
        why = text.why.map(Self.span)
        relation = text.relation.map { $0.map(Self.span) }.filter { !$0.isEmpty }
        fold = text.fold.map(Self.span)
        details = card.details.body.map(Self.span)
        change = card.details.change.flatMap { $0.isEmpty ? nil : $0 }
    }

    private static func span(_ segment: PermissionCard.Segment) -> Span {
        if let mark = segment.mark { return Span(text: segment.text, style: .mark(mark)) }
        if segment.code { return Span(text: segment.text, style: .code) }
        return Span(text: segment.text, style: segment.label ? .label : .plain)
    }

    /// The title as plain text: the Needs you card's title (agent.rs
    /// `title_text`).
    var plainTitle: String { title.map(\.text).joined() }

    /// Whether the card has the formal layout: its rows are label/value
    /// fields (desktop `CardView::formal`).
    var formal: Bool { heading != nil }

    /// The header with its dot: "● Permission request · <category>", or the
    /// risk line alone on an earlier card (desktop `CardView::header`).
    var header: String {
        guard let heading else { return risk }
        return "● \(heading) · " + risk.dropFirst(2)
    }

    /// A field row as its label (without the trailing colon) and its value
    /// (desktop `field_parts`).
    static func field(_ row: [Span]) -> (label: String?, value: [Span]) {
        guard let first = row.first, first.style == .label else { return (nil, row) }
        var label = first.text
        while let last = label.last, last == " " || last == ":" || last == "：" { label.removeLast() }
        return (label, Array(row.dropFirst()))
    }

    /// The vectors' flat form of a section: code in backticks, marked spans
    /// in brackets, labels as they read.
    static func flat(_ spans: [Span]) -> String {
        spans.map { span in
            switch span.style {
            case .plain, .label: return span.text
            case .code: return "`\(span.text)`"
            case .mark: return "[\(span.text)]"
            }
        }
        .joined()
    }

    /// Every section flattened (the vectors' `lines`).
    struct Lines: Equatable {
        var heading: String?
        var risk: String
        var tone: String
        var title: String
        var relation: [String]
        var why: String
        var fold: String
        var bodyLabel: String?
        var details: String
        var more: [String]
    }

    var lines: Lines {
        Lines(
            heading: heading, risk: risk, tone: tone.rawValue, title: Self.flat(title),
            relation: relation.map(Self.flat), why: Self.flat(why), fold: Self.flat(fold), bodyLabel: bodyLabel,
            details: Self.flat(details), more: more.map(Self.flat))
    }

    /// What VoiceOver reads for a marked kind.
    static func markName(_ kind: String) -> String {
        switch kind {
        case "sensitive": return "secret file"
        case "outside-host": return "outside host"
        case "outside-path": return "outside the project"
        case "permission-system": return "permission system"
        case "other-task": return "another chat's work"
        case "remote": return "remote"
        default: return kind.replacingOccurrences(of: "-", with: " ")
        }
    }

    /// The details as read out: each marked span followed by its kind.
    var detailsSpoken: String {
        details.map { span in
            if case .mark(let kind) = span.style { return "\(span.text) (\(Self.markName(kind)))" }
            return span.text
        }
        .joined()
    }
}

/// The card's sections above the unchanged buttons. The formal layout
/// (docs/development/permission-card-2.md): the header, the title (left out
/// where the card's head already says it), the fields, a thin rule, the
/// required line, and the folded Details. An earlier card: the risk, the
/// consequence, why, the relation, the fold. System typography and colours,
/// plates without borders.
struct PermissionCardSections: View {
    let model: PermissionCardModel
    /// The title is the Needs you card's own head.
    var showsTitle = true
    /// The header says "Permission request" too; the composer panel's own
    /// header already does, so it shows the category alone.
    var showsHeading = false
    /// A size following Dynamic Type (in a card) or fixed (over the composer).
    let sans: (CGFloat, Font.Weight) -> Font
    /// The plate the details sit on, concentric with what holds it.
    let plate: (AnyView) -> AnyView
    @State private var expanded = false

    var body: some View {
        if model.formal { formalBody } else { earlierBody }
    }

    private var formalBody: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(showsHeading ? model.header : model.risk)
                .font(sans(12, .medium))
                .foregroundStyle(model.tone == .warning ? Theme.warning : Theme.textMuted)
                .accessibilityIdentifier("permission-card-risk")
            if showsTitle {
                Text(attributed(model.title, size: 16, weight: .medium))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("permission-question")
            }
            fields(model.relation)
                .accessibilityIdentifier("permission-card-fields")
            Rectangle()
                .fill(Theme.textMuted.opacity(0.25))
                .frame(height: 0.5)
            paragraph(model.why)
                .accessibilityIdentifier("permission-card-why")
            formalFold
            changeBlock
        }
    }

    /// Label/value rows: the label muted in its own column.
    private func fields(_ rows: [[PermissionCardModel.Span]]) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                let parts = PermissionCardModel.field(row)
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    if let label = parts.label {
                        Text(label)
                            .font(sans(13, .regular))
                            .foregroundStyle(Theme.textMuted)
                            .frame(width: 96, alignment: .leading)
                    }
                    Text(attributed(parts.value, size: 13, weight: .regular))
                        .foregroundStyle(Theme.text)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .accessibilityElement(children: .combine)
            }
        }
    }

    private var formalFold: some View {
        DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 8) {
                if let label = model.bodyLabel {
                    Text(label)
                        .font(sans(11, .medium))
                        .foregroundStyle(Theme.textMuted)
                }
                plate(
                    AnyView(
                        Text(attributed(model.details, size: 12, weight: .regular, code: true))
                            .foregroundStyle(Theme.text)
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityLabel(model.detailsSpoken)
                            .accessibilityIdentifier("permission-card-details")))
                if !model.more.isEmpty {
                    fields(model.more)
                        .accessibilityIdentifier("permission-card-more")
                }
            }
            .padding(.top, 8)
        } label: {
            Text(attributed(model.fold, size: 13, weight: .regular, muted: true))
                .foregroundStyle(Theme.textMuted)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .tint(Theme.textMuted)
        .accessibilityIdentifier("permission-card-fold")
    }

    @ViewBuilder private var changeBlock: some View {
        if let change = model.change {
            VStack(alignment: .leading, spacing: 6) {
                Text("Change")
                    .font(sans(11, .medium))
                    .foregroundStyle(Theme.textMuted)
                plate(
                    AnyView(
                        Text(change)
                            .font(Theme.mono(11.5))
                            .foregroundStyle(Theme.text.opacity(0.9))
                            .textSelection(.enabled)
                            .lineLimit(24)
                            .frame(maxWidth: .infinity, alignment: .leading)))
            }
        }
    }

    private var earlierBody: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(model.risk)
                .font(sans(12, .medium))
                .foregroundStyle(model.tone == .warning ? Theme.warning : Theme.textMuted)
                .accessibilityIdentifier("permission-card-risk")
            if showsTitle {
                Text(attributed(model.title, size: 16, weight: .medium))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("permission-question")
            }
            paragraph(model.why)
                .accessibilityIdentifier("permission-card-why")
            ForEach(Array(model.relation.enumerated()), id: \.offset) { _, line in
                paragraph(line)
            }
            fold
            if let change = model.change {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Change")
                        .font(sans(11, .medium))
                        .foregroundStyle(Theme.textMuted)
                    plate(
                        AnyView(
                            Text(change)
                                .font(Theme.mono(11.5))
                                .foregroundStyle(Theme.text.opacity(0.9))
                                .textSelection(.enabled)
                                .lineLimit(24)
                                .frame(maxWidth: .infinity, alignment: .leading)))
                }
            }
        }
    }

    private func paragraph(_ spans: [PermissionCardModel.Span]) -> some View {
        Text(attributed(spans, size: 14, weight: .regular))
            .foregroundStyle(Theme.text)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var fold: some View {
        DisclosureGroup(isExpanded: $expanded) {
            plate(
                AnyView(
                    Text(attributed(model.details, size: 12, weight: .regular, code: true))
                        .foregroundStyle(Theme.text)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityLabel(model.detailsSpoken)
                        .accessibilityIdentifier("permission-card-details"))
            )
            .padding(.top, 8)
        } label: {
            Text(attributed(model.fold, size: 13, weight: .regular, muted: true))
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .tint(Theme.textMuted)
        .accessibilityIdentifier("permission-card-fold")
    }

    /// The spans as one text: code in the code face, labels muted, marked
    /// targets on the inline-code wash.
    private func attributed(
        _ spans: [PermissionCardModel.Span], size: CGFloat, weight: Font.Weight, code: Bool = false,
        muted: Bool = false
    ) -> AttributedString {
        var out = AttributedString()
        for span in spans {
            var piece = AttributedString(span.text)
            piece.font = code ? Theme.mono(size) : sans(size, weight)
            switch span.style {
            case .plain:
                break
            case .code:
                // A step under the words around it: the code face runs wide.
                piece.font = Theme.mono(size - 2)
            case .label:
                piece.foregroundColor = Theme.textMuted
            case .mark:
                piece.backgroundColor = Theme.inlineCodeWash
                piece.font = Theme.mono(size, weight: .medium)
            }
            if muted, span.style != .code { piece.foregroundColor = Theme.textMuted }
            out += piece
        }
        return out
    }
}
