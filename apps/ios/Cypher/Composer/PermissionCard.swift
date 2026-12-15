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
        /// Every card but a floor one: the header's shield.
        case neutral
        /// A floor row holds it: the header's warning triangle. Only the
        /// icon shows the tone, in the same neutral ink; no text is coloured
        /// (docs/development/permission-card-3.md).
        case warning

        /// The header's icon (desktop `permission_draw::tone_icon`); the
        /// Needs you item for the request draws the same one, in the same
        /// neutral ink.
        var icon: LineIcon { self == .warning ? .dangerTriangle : .shieldCheck }

        /// A card's tone: a floor row holds it, or not (agent.rs
        /// `PermissionCard::tone`; the vectors' `tone`).
        init(_ card: PermissionCard) { self = card.floor == nil ? .neutral : .warning }

        /// A session's ask as Needs you draws it (entities.rs
        /// `SessionAsk::tone`): nil for a question or a blocked goal; a
        /// permission prompt from an engine before the tone is neutral.
        init?(_ ask: SessionAsk) {
            guard ask.permission != nil, ask.goal == nil else { return nil }
            self = ask.tone.flatMap(Tone.init(rawValue:)) ?? .neutral
        }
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

    /// The category (the wire's `risk` label): the header's second half.
    let category: String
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
        category = text.risk
        heading = text.heading
        bodyLabel = text.bodyLabel
        more = text.more.map { $0.map(Self.span) }.filter { !$0.isEmpty }
        tone = Tone(card)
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

    /// What the header says before the category where the card has no
    /// heading of its own (desktop `DEFAULT_HEADING`).
    static let defaultHeading = "Permission request"

    /// The header line's words: "Permission request · <category>", or the
    /// category alone on an earlier card, whose surfaces put their own
    /// "Permission request" ahead of it (desktop `CardView::header`; the
    /// vectors' `header`).
    var header: String {
        guard let heading else { return category }
        return "\(heading) · \(category)"
    }

    /// The header as drawn: "Permission request" in the muted header ink, a
    /// thin middle dot lighter still, the category in the body ink and
    /// semibold (desktop `permission_draw::header_text`). Never who asks: a
    /// subagent's request names it in the card's "Requested by" field only
    /// (docs/development/permission-card-3b.md).
    static func headerText(
        heading: String, category: String?, font: (Font.Weight) -> Font
    ) -> AttributedString {
        var out = AttributedString(heading)
        out.font = font(.medium)
        out.foregroundColor = Theme.textMuted
        if let category, !category.isEmpty {
            var dot = AttributedString(" · ")
            dot.font = font(.regular)
            dot.foregroundColor = Theme.textFaint
            var name = AttributedString(category)
            name.font = font(.semibold)
            name.foregroundColor = Theme.text
            out += dot + name
        }
        return out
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
        var category: String
        var header: String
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
            heading: heading, category: category, header: header, tone: tone.rawValue, title: Self.flat(title),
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

/// The card's spacing, one place for every gap on it (desktop
/// `permission_draw::CardSizes`; docs/development/permission-card-3.md).
enum PermissionCardMetrics {
    /// Between the field rows (and the rows inside the fold).
    static let fieldGap: CGFloat = 9
    /// Between the header line and the title.
    static let titleAbove: CGFloat = 11
    /// Below the title, above the first field.
    static let titleBelow: CGFloat = 13
    /// Above and below the thin rule over the required line.
    static let ruleAbove: CGFloat = 14
    static let ruleBelow: CGFloat = 11
    /// Above the Details fold (and a write's change).
    static let foldAbove: CGFloat = 12
    /// Above the button row, where the card sets it (the composer panel's).
    static let actionsAbove: CGFloat = 15
    /// The body's line height, as a multiple of its size.
    static let lineHeight: CGFloat = 1.55

    /// The leading that brings the system face at `size` to `lineHeight`.
    static func lineSpacing(_ size: CGFloat) -> CGFloat {
        max(0, size * lineHeight - UIFont.systemFont(ofSize: size).lineHeight)
    }
}

/// The card's sections above the unchanged buttons. The formal layout
/// (docs/development/permission-card-2.md, -3.md): the header line
/// ("Permission request · <category>", where the surface has no header of
/// its own), the title (left out where the card's head already says it),
/// the fields, a thin rule, the required line, and the folded Details. An
/// earlier card: the header, the consequence, why, the relation, the fold.
/// System typography, neutral ink, plates without borders.
struct PermissionCardSections: View {
    let model: PermissionCardModel
    /// The title is the Needs you card's own head.
    var showsTitle = true
    /// The card draws its header line; the composer panel's own header is
    /// that line already.
    var showsHeading = false
    /// A size following Dynamic Type (in a card) or fixed (over the composer).
    let sans: (CGFloat, Font.Weight) -> Font
    /// The plate the details sit on, concentric with what holds it.
    let plate: (AnyView) -> AnyView
    @State private var expanded = false

    private typealias M = PermissionCardMetrics

    var body: some View {
        if model.formal { formalBody } else { earlierBody }
    }

    /// The header line: the tone's icon in neutral ink, then the words.
    private var headerLine: some View {
        HStack(alignment: .center, spacing: 6) {
            LineIconView(model.tone.icon, size: 13, color: Theme.textMuted)
                .accessibilityHidden(true)
            Text(
                PermissionCardModel.headerText(
                    heading: model.heading ?? PermissionCardModel.defaultHeading,
                    category: model.category, font: { sans(12, $0) })
            )
            .fixedSize(horizontal: false, vertical: true)
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("permission-card-header")
    }

    /// The header (where drawn) and the title: what opens the card.
    @ViewBuilder private var opening: some View {
        if showsHeading { headerLine }
        if showsTitle {
            codeText(model.title, size: 16, weight: .semibold)
                .lineSpacing(M.lineSpacing(16) * 0.6)
                .foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, showsHeading ? M.titleAbove : 0)
                .accessibilityIdentifier("permission-question")
        }
    }

    private var opens: Bool { showsHeading || showsTitle }

    private var formalBody: some View {
        VStack(alignment: .leading, spacing: 0) {
            opening
            fields(model.relation)
                .padding(.top, opens ? M.titleBelow : 0)
                .accessibilityIdentifier("permission-card-fields")
            Rectangle()
                .fill(Theme.textMuted.opacity(0.25))
                .frame(height: 0.5)
                .padding(.top, M.ruleAbove)
            paragraph(model.why)
                .padding(.top, M.ruleBelow)
                .accessibilityIdentifier("permission-card-why")
            formalFold
                .padding(.top, M.foldAbove)
            changeBlock
        }
    }

    /// Label/value rows: the label muted in its own column.
    private func fields(_ rows: [[PermissionCardModel.Span]]) -> some View {
        VStack(alignment: .leading, spacing: M.fieldGap) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                let parts = PermissionCardModel.field(row)
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    if let label = parts.label {
                        Text(label)
                            .font(sans(13, .regular))
                            .foregroundStyle(Theme.textMuted)
                            .frame(width: 96, alignment: .leading)
                    }
                    codeText(parts.value, size: 13, weight: .regular)
                        .lineSpacing(M.lineSpacing(13))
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
            VStack(alignment: .leading, spacing: M.fieldGap) {
                if let label = model.bodyLabel {
                    Text(label)
                        .font(sans(11, .medium))
                        .foregroundStyle(Theme.textMuted)
                }
                plate(
                    AnyView(
                        codeText(model.details, size: 12, weight: .regular, code: true)
                            .lineSpacing(M.lineSpacing(12) * 0.6)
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
            .padding(.top, M.fieldGap)
        } label: {
            codeText(model.fold, size: 13, weight: .regular, muted: true)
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
            .padding(.top, M.foldAbove)
        }
    }

    private var earlierBody: some View {
        VStack(alignment: .leading, spacing: 0) {
            opening
            paragraph(model.why)
                .padding(.top, opens ? M.titleBelow : 0)
                .accessibilityIdentifier("permission-card-why")
            ForEach(Array(model.relation.enumerated()), id: \.offset) { _, line in
                paragraph(line)
                    .padding(.top, M.fieldGap)
            }
            fold
                .padding(.top, M.foldAbove)
            changeBlock
        }
    }

    private func paragraph(_ spans: [PermissionCardModel.Span]) -> some View {
        codeText(spans, size: 14, weight: .regular)
            .lineSpacing(M.lineSpacing(14))
            .foregroundStyle(Theme.text)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var fold: some View {
        DisclosureGroup(isExpanded: $expanded) {
            plate(
                AnyView(
                    codeText(model.details, size: 12, weight: .regular, code: true)
                        .foregroundStyle(Theme.text)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityLabel(model.detailsSpoken)
                        .accessibilityIdentifier("permission-card-details"))
            )
            .padding(.top, M.fieldGap)
        } label: {
            codeText(model.fold, size: 13, weight: .regular, muted: true)
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .tint(Theme.textMuted)
        .accessibilityIdentifier("permission-card-fold")
    }

    /// The spans as one text, drawn with the transcript's inline-code box.
    private func codeText(
        _ spans: [PermissionCardModel.Span], size: CGFloat, weight: Font.Weight, code: Bool = false,
        muted: Bool = false
    ) -> some View {
        let pieces = PermissionCardModel.pieces(spans, size: size, code: code, muted: muted) { sans($0, weight) }
        return InlineCodeText.text(pieces)
            .textRenderer(InlineCodeRenderer(color: Theme.inlineCodeWash))
            // Text that starts with code is set in by the box's padding, so
            // the box starts at the value column's edge (desktop
            // `CodeWashes::lead_inset`).
            .padding(.leading, InlineCodeText.leadingInset(pieces))
    }
}

extension PermissionCardModel {
    /// The spans as `InlineCodeText` pieces: code in the code face, labels
    /// muted, code and marked targets on inline code's rounded, padded box
    /// (desktop `permission_draw::runs`). Inside a monospace base (`code`,
    /// the details) only marks wash. `sans` gives the base face at a size.
    static func pieces(
        _ spans: [Span], size: CGFloat, code: Bool, muted: Bool, sans: (CGFloat) -> Font
    ) -> [InlineCodeText.Piece] {
        spans.map { span in
            var piece = AttributedString(span.text)
            piece.font = code ? Theme.mono(size) : sans(size)
            var wash: UIFont?
            switch span.style {
            case .plain:
                break
            case .code:
                // A step under the words around it: the code face runs wide.
                piece.font = Theme.mono(size - 2)
                if !code { wash = Theme.monoUI(UIFontMetrics.default.scaledValue(for: size - 2)) }
            case .label:
                piece.foregroundColor = Theme.textMuted
            case .mark:
                piece.font = Theme.mono(size, weight: .medium)
                wash = Theme.monoUI(UIFontMetrics.default.scaledValue(for: size), weight: .medium)
            }
            if muted, span.style != .code { piece.foregroundColor = Theme.textMuted }
            return InlineCodeText.Piece(text: piece, code: wash)
        }
    }
}
