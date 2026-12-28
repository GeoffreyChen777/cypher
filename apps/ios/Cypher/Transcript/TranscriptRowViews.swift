// Transcript row views: user bubble, prose with veil, tool groups and chips,
// status glyphs, error and input chips (transcript.rs row renderers).

import SwiftUI
import os

// MARK: - User bubble (transcript.rs:1671)

/// Caches a user bubble's parsed attachments and styled `NSAttributedString`
/// so parent re-renders never rebuild `Mentions.inlineRuns` or `TranscriptTextStyle.inline`.
@MainActor
private final class UserBubbleTextMemo {
    private var lastRaw: String?
    private var lastParsed = ParsedUserMessage(text: "", attachments: [])
    private var lastAttributed = NSAttributedString()

    func resolve(_ raw: String) -> (parsed: ParsedUserMessage, attributed: NSAttributedString) {
        if lastRaw == raw {
            return (lastParsed, lastAttributed)
        }
        let parsed = parseUserMessageImages(raw)
        let attributed: NSAttributedString =
            if parsed.text.isEmpty {
                NSAttributedString()
            } else {
                TranscriptTextStyle.inline(Mentions.inlineRuns(parsed.text))
            }
        lastRaw = raw
        lastParsed = parsed
        lastAttributed = attributed
        return (parsed, attributed)
    }
}

struct UserBubble: View {
    @Environment(\.commentDrafts) private var commentDrafts
    let text: String
    var pending = false
    var isSteer = false
    /// Sent again by the host after a failed turn (context recovery).
    var recovery: ContextRecovery? = nil
    /// The comments the prompt carried, over the bubble.
    var comments: [MessageComment] = []
    /// The chat's host device — where attachment files live (read-back key).
    var deviceId = ""
    @State private var memo = UserBubbleTextMemo()

    var body: some View {
        // Attachment refs ride the message text (message-attachments.ts
        // transport); split them out and render thumbnails above the bubble,
        // exactly like the desktop's user rows.
        let resolved = memo.resolve(text)
        let parsed = resolved.parsed
        VStack(alignment: .trailing, spacing: 4) {
            if isSteer {
                Label("Steer", systemImage: "arrow.turn.down.right")
                    .font(Theme.sans(11, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
                    .padding(.trailing, 12)
                    // One element reading "Steer": the icon's own name ("Arrow
                    // Turning Down Then Right") is noise, and split elements
                    // both carried the identifier.
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("Steer")
                    .accessibilityIdentifier("steer-label")
            }
            // A prompt sent again after a failed turn is captioned in the
            // same place and voice as a steer.
            if let recovery {
                RecoveryCaption(record: recovery)
            }
            VStack(alignment: .trailing, spacing: 8) {
                if !parsed.attachments.isEmpty, !deviceId.isEmpty {
                    UserAttachmentsStrip(deviceId: deviceId, attachments: parsed.attachments)
                }
                // render.rs `render_user_row`: the comments sit between the
                // attachment strip and the bubble, 6pt over it.
                VStack(alignment: .trailing, spacing: 6) {
                    if !comments.isEmpty {
                        UserComments(comments: comments)
                    }
                    if !parsed.text.isEmpty {
                        bubble(resolved.attributed)
                    }
                }
            }
        }
        .opacity(pending ? 0.65 : 1)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func bubble(_ attributed: NSAttributedString) -> some View {
        SelectableTranscriptText(attributed: attributed, hugsContent: true)
            .environment(\.commentDrafts, pending ? nil : commentDrafts)
            .padding(.horizontal, 16)
            // Optical centering for the native text line box: move
            // the text up 1pt while preserving the bubble's height.
            .padding(.top, 9)
            .padding(.bottom, 11)
            .background(
                Theme.userBubble.opacity(isSteer ? 0.55 : 1),
                in: RoundedRectangle(cornerRadius: Theme.bubbleRadius)
            )
            .overlay {
                RoundedRectangle(cornerRadius: Theme.bubbleRadius)
                    .strokeBorder(isSteer ? Theme.border : .clear, lineWidth: 1)
                    .allowsHitTesting(false)
            }
            .frame(maxWidth: TranscriptView.maxContentWidth * 0.8, alignment: .trailing)
    }
}

// MARK: - Sent comments (transcript/rows.rs `user_comments`)

/// The comments a prompt carried, right-aligned over its bubble and capped
/// like it: each quote as one muted line over what the user wrote about it,
/// behind a 2pt rule. Dimmed with the bubble while the send is pending (the
/// bubble's own opacity). A long press offers to copy the whole quote or the
/// comment.
struct UserComments: View {
    let comments: [MessageComment]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(Array(comments.enumerated()), id: \.offset) { _, comment in
                UserCommentView(comment: comment)
            }
        }
        .frame(maxWidth: TranscriptView.maxContentWidth * 0.8, alignment: .trailing)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("user-comments")
    }

    /// composer layout.rs `comment_quote_preview`: line breaks folded to
    /// spaces, cut at 120 characters.
    static func quotePreview(_ quote: String) -> String {
        let single = quote.replacingOccurrences(of: "\r\n", with: " ").replacingOccurrences(of: "\n", with: " ")
        return single.count > 120 ? String(single.prefix(120)) + "\u{2026}" : single
    }
}

private struct UserCommentView: View {
    let comment: MessageComment

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(UserComments.quotePreview(comment.quote))
                .font(Theme.sans(11.5, relativeTo: .caption))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(1)
                .truncationMode(.tail)
            Text(comment.comment)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.text)
                .lineSpacing(2)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.leading, 10)
        .overlay(alignment: .leading) {
            Rectangle().fill(Theme.border).frame(width: 2)
        }
        .contentShape(.contextMenuPreview, RoundedRectangle(cornerRadius: 6).inset(by: -4))
        .contextMenu {
            Button("Copy Quote", systemImage: "text.quote") { UIPasteboard.general.string = comment.quote }
            Button("Copy Comment", systemImage: "doc.on.doc") { UIPasteboard.general.string = comment.comment }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityAction(named: "Copy Quote") { UIPasteboard.general.string = comment.quote }
        .accessibilityAction(named: "Copy Comment") { UIPasteboard.general.string = comment.comment }
        .accessibilityLabel(
            "Comment on \u{201c}\(UserComments.quotePreview(comment.quote))\u{201d}: \(comment.comment)"
        )
        .accessibilityIdentifier("user-comment")
    }
}

// MARK: - Context recovery caption (transcript/recovery.rs)

/// "Restarted with context" over a recovered prompt's bubble: the muted
/// restart glyph and label, inset to the bubble's text like the steer label.
/// Where the desktop opens its card on hover, tapping opens it here.
struct RecoveryCaption: View {
    let record: ContextRecovery
    @State private var showing = false

    var body: some View {
        Button {
            showing = true
        } label: {
            HStack(spacing: 4) {
                LineIconView(.restart, size: 12, color: Theme.textMuted)
                Text(record.captionLabel)
                    .font(Theme.sans(11, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
            }
            .padding(.trailing, 12)
            .frame(minHeight: 22)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(record.captionLabel)
        .accessibilityHint("Shows the context added to this message")
        .accessibilityIdentifier("recovery-caption")
        .popover(isPresented: $showing) {
            RecoveryCard(record: record)
        }
    }
}

/// The caption's card: where the conversation restarted, what set the
/// recovery off, the work the failed attempt had already done, and the
/// context the agent received (each scrollable when long).
struct RecoveryCard: View {
    let record: ContextRecovery

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            section("Restarted from") { value(record.restartLabel) }
            section("Triggered by") {
                VStack(alignment: .leading, spacing: 3) {
                    value(record.triggerLabel)
                    if !record.excerpt.isEmpty {
                        Text(record.excerpt)
                            .font(Theme.sans(12.5, relativeTo: .footnote))
                            .foregroundStyle(Theme.textMuted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            if let alreadyDone = record.alreadyDone {
                section("Already done") { scrollingBody(alreadyDone) }
            }
            section("Added context") { scrollingBody(record.context) }
            if let model = record.model {
                Text("Written by \(model)")
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .padding(14)
        .frame(width: 320, alignment: .leading)
        .presentationCompactAdaptation(.popover)
        .accessibilityIdentifier("recovery-card")
    }

    private func section(_ label: String, @ViewBuilder content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(Theme.sans(11.5, weight: .medium, relativeTo: .caption))
                .foregroundStyle(Theme.textFaint)
            content()
        }
    }

    private func value(_ text: String) -> some View {
        Text(text)
            .font(Theme.sans(14, relativeTo: .subheadline))
            .foregroundStyle(Theme.text)
            .fixedSize(horizontal: false, vertical: true)
    }

    /// A boxed, selectable body that scrolls once it outgrows the card.
    private func scrollingBody(_ text: String) -> some View {
        ScrollView {
            value(text)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(maxHeight: 220)
        .fixedSize(horizontal: false, vertical: true)
        .background(whiteAlpha(0.04), in: RoundedRectangle(cornerRadius: 10))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(whiteAlpha(0.06), lineWidth: 1)
                .allowsHitTesting(false))
    }
}

// MARK: - Prose row with veil

/// Caches a prose row's base `NSAttributedString` (and its lazy character-to-UTF-16
/// table for veil fade ranges) so animation ticks and parent re-renders never
/// rebuild `TranscriptTextStyle.prose(blocks)` when the blocks and tone have not
/// changed. Non-`@Observable` reference type held in `@State` (like
/// `TopicAbstractMemo`), so updates during `body` trigger no SwiftUI state warning.
@MainActor
final class ProseTextMemo {
    struct Key: Equatable {
        var blocks: [MDBlock]
        var muted: Bool
    }

    private struct Entry {
        var key: Key
        var attributed: NSAttributedString
        var characterCount: Int
        var utf16Offsets: [Int]?
    }

    private var entry: Entry?
    /// How many times `TranscriptTextStyle.prose` has been built (tests).
    private(set) var builds = 0

    func resolve(blocks: [MDBlock], muted: Bool) -> NSAttributedString {
        let key = Key(blocks: blocks, muted: muted)
        if let entry, entry.key == key { return entry.attributed }
        builds += 1
        var built = TranscriptTextStyle.prose(blocks)
        if muted { built = TranscriptTextStyle.muted(built) }
        let immutable = (built.copy() as? NSAttributedString) ?? NSAttributedString(attributedString: built)
        entry = Entry(key: key, attributed: immutable, characterCount: immutable.string.count, utf16Offsets: nil)
        return immutable
    }

    var characterCount: Int { entry?.characterCount ?? 0 }

    /// Converts `veil`'s actively fading character-offset segments at `date`
    /// into UTF-16 `VeilFadeSegment`s for paint-only application.
    func veilSegments(for veil: RowVeil, at date: Date) -> [VeilFadeSegment] {
        guard var current = entry, current.characterCount > 0 else { return [] }
        let segments = veil.segments(totalLength: current.characterCount, at: date)
        var fading: [VeilFadeSegment] = []
        for segment in segments where segment.alpha < 1 {
            let lower = max(0, segment.range.lowerBound)
            let upper = min(current.characterCount, segment.range.upperBound)
            guard lower < upper else { continue }
            let offsets: [Int]
            if let cached = current.utf16Offsets {
                offsets = cached
            } else {
                var table: [Int] = []
                table.reserveCapacity(current.characterCount + 1)
                var utf16 = 0
                table.append(0)
                for ch in current.attributed.string {
                    utf16 += ch.utf16.count
                    table.append(utf16)
                }
                current.utf16Offsets = table
                entry = current
                offsets = table
            }
            let range = NSRange(location: offsets[lower], length: offsets[upper] - offsets[lower])
            if range.length > 0 {
                fading.append(VeilFadeSegment(range: range, alpha: segment.alpha))
            }
        }
        return fading
    }
}

/// A run of prose blocks as one selectable text, so a drag selection can
/// cross its paragraphs, headings and list items. While streaming, the
/// row's appended text fades in (paint only), and the timeline stops ticking
/// as soon as the latest chunk finishes fading.
struct ProseRowView: View {
    let row: TranscriptRow
    let blocks: [MDBlock]
    let streaming: Bool
    let veils: VeilStore
    @State private var memo = ProseTextMemo()

    var body: some View {
        let base = memo.resolve(blocks: blocks, muted: row.muted)
        let veil = streaming ? veils.veil(for: row.id, seeded: false) : nil
        let deadline: Date?
        if let veil {
            let now = Date()
            veil.noteLength(memo.characterCount, now: now)
            deadline = veil.activeUntil(at: now)
        } else {
            deadline = nil
        }
        // Keep the native text view's identity when a live block settles,
        // so an active selection is not destroyed.
        return TimelineView(VeilTimelineSchedule(deadline: deadline)) { context in
            let segments = veil.map { memo.veilSegments(for: $0, at: context.date) } ?? []
            SelectableTranscriptText(attributed: base, veil: segments)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .onChange(of: streaming) { _, isStreaming in
            if !isStreaming { veils.drop(row.id) }
        }
        .onDisappear { veils.drop(row.id) }
    }
}

// MARK: - Tool group (transcript.rs render_tool_group)

/// Per-row memo for `ToolGroupView`'s summary header so width reflows and
/// scroll realization passes do not re-scan `ToolCatalogue` on unchanged groups.
private final class ToolSummaryMemo {
    private var cachedTools: [ToolItem]?
    private var cachedBundle: ToolGroupSummaryBundle?

    func resolve(for tools: [ToolItem]) -> ToolGroupSummaryBundle {
        if let cachedBundle, cachedTools == tools {
            return cachedBundle
        }
        let bundle = toolGroupSummaryBundle(tools)
        cachedTools = tools
        cachedBundle = bundle
        return bundle
    }
}

struct ToolGroupView: View {
    let tools: [ToolItem]
    let open: Bool
    /// Part of a work run: the run's toggle is the header, so only the
    /// chips show.
    var nested = false
    /// Leading chips folded away: by the group's own cap (`ToolCallCap`), or
    /// in a work run by the run's (`TranscriptRow.skip`).
    var hidden = 0
    /// The group is over the cap: a row over its chips shows the earlier
    /// calls, or folds them back. A work run draws that row itself.
    var overflows = false
    let userToggled: Bool
    /// Part ids of the chips whose detail is open.
    let openChips: Set<String>
    let toggleChip: (String) -> Void
    var toggleOverflow: () -> Void = {}
    let toggle: () -> Void
    @State private var summaryMemo = ToolSummaryMemo()

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Header stays quiet even on failure — chips carry the red.
            if !nested { header }

            if open {
                VStack(alignment: .leading, spacing: 0) {
                    if overflows {
                        ToolOverflowRow(label: ToolCallCap.label(tools: hidden), revealed: hidden == 0) {
                            toggleOverflow()
                        }
                    }
                    // Keyed by its place in the whole group, so a chip keeps
                    // its identity as the ones before it fold or show.
                    ForEach(Array(tools.enumerated().dropFirst(hidden)), id: \.offset) { _, tool in
                        ToolChipRow(tool: tool, open: openChips.contains(tool.id)) {
                            toggleChip(tool.id)
                        }
                    }
                }
                .padding(.top, nested ? 0 : 2)
            }
        }
    }

    private var header: some View {
        let bundle = summaryMemo.resolve(for: tools)
        return SummaryHeaderToggle(
            open: open,
            summary: bundle.summary,
            items: bundle.items,
            identifier: "tool-group-toggle",
            toggle: toggle)
    }
}

/// Shared geometry and surface alphas for the Option A frameless narrative
/// timeline rail on iOS: the 1pt rail centers directly under
/// `SummaryHeaderToggle`'s 18pt chevron tile (center x = 9.0 -> rail left 8.5).
enum TimelineMetrics {
    static let railX: CGFloat = 8.5
    static let railAlpha: Double = 0.10
    static let dotSize: CGFloat = 6
    static let dotX: CGFloat = 6
    /// Leading inset of narrative thought and overflow rows past the rail.
    static let narrativeLeading: CGFloat = 16
    /// Leading inset of depth-0 tool rows past the rail (4pt deeper than
    /// narrative thoughts so actions visually sit under their thought beat).
    static let toolLeading: CGFloat = 20
    /// Subtle frameless surface alpha (surface appears only when expanded).
    static let openSurfaceAlpha: Double = 0.038
}

/// Optional circular node anchored to the primary timeline rail.
enum TimelineNodeKind {
    /// Hollow circle aligned to a narrative thought line.
    case thought(dotTop: CGFloat)
    /// Solid muted dot aligned to a running tool row's header.
    case running(dotTop: CGFloat)
}

/// Full-height 1pt vertical rail centered under the disclosure chevron,
/// optionally punctuated by a 6pt circular node aligned to the row's header.
struct TimelineRailOverlay: View {
    var node: TimelineNodeKind?

    var body: some View {
        ZStack(alignment: .topLeading) {
            Rectangle()
                .fill(whiteAlpha(TimelineMetrics.railAlpha))
                .frame(width: 1)
                .frame(maxHeight: .infinity)
                .padding(.leading, TimelineMetrics.railX)
            if let node {
                switch node {
                case .thought(let dotTop):
                    Circle()
                        .fill(Theme.bg)
                        .overlay(
                            Circle()
                                .stroke(Theme.textFaint.opacity(0.75), lineWidth: 1)
                        )
                        .frame(width: TimelineMetrics.dotSize, height: TimelineMetrics.dotSize)
                        .padding(.leading, TimelineMetrics.dotX)
                        .padding(.top, dotTop)
                case .running(let dotTop):
                    Circle()
                        .fill(Theme.textMuted)
                        .frame(width: TimelineMetrics.dotSize, height: TimelineMetrics.dotSize)
                        .padding(.leading, TimelineMetrics.dotX)
                        .padding(.top, dotTop)
                }
            }
        }
        .allowsHitTesting(false)
    }
}

/// The row over the calls a tool group or a work run shows (transcript.rs
/// `tool_overflow_row`, `render_run_overflow`): "Show N earlier tool calls"
/// while the cap folds some away, "Show fewer tool calls" once the reader
/// revealed them. Quiet text on the timeline rail; the whole row taps.
struct ToolOverflowRow: View {
    let label: String
    /// The earlier calls are showing: a tap folds them back.
    let revealed: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 6) {
                Text("···")
                    .font(Theme.sans(11, weight: .medium))
                    .foregroundStyle(Theme.textFaint.opacity(0.75))
                    .accessibilityHidden(true)
                Text(label)
                    .font(Theme.sans(11.5))
                    .foregroundStyle(Theme.textFaint)
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .frame(height: 24)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 6))
        .padding(.leading, TimelineMetrics.narrativeLeading)
        .padding(.vertical, 1)
        .overlay(alignment: .leading) { TimelineRailOverlay() }
        .accessibilityLabel(label)
        .accessibilityValue(revealed ? "Expanded" : "Collapsed")
        .accessibilityIdentifier("tool-overflow")
    }
}

/// A thought inside a work run (transcript.rs `render_thought_chip`): a
/// frameless narrative beat anchored to a hollow node on the run's timeline
/// rail, showing the thought's first line directly. Tapping shows or hides its
/// prose below.
struct ThoughtChipRow: View {
    let live: Bool
    let preview: String
    let open: Bool
    let toggle: () -> Void

    /// Expanded thought prose aligns with the thought beat text above it
    /// (narrative leading 16 + inner horizontal padding 8).
    static let textInset: CGFloat = TimelineMetrics.narrativeLeading + 8
    private static let radius: CGFloat = 6
    private static let topPad: CGFloat = 3
    private static let lineHeight: CGFloat = 26

    private var displayText: String {
        let trimmed = preview.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return live ? "Thinking…" : "Thought" }
        return preview
    }

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 6) {
                Text(displayText)
                    .font(Theme.sans(12.5, weight: open ? .medium : .regular))
                    .foregroundStyle(open ? Theme.text : Theme.text.opacity(0.86))
                    .lineLimit(1)
                Spacer(minLength: 0)
                if live { ToolStatusIcon(status: .running) }
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textFaint.opacity(open ? 0.8 : 0.35))
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 16, height: 16)
            }
            .padding(.horizontal, 8)
            .frame(height: Self.lineHeight)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: Self.radius))
        .padding(.leading, TimelineMetrics.narrativeLeading)
        .padding(.top, Self.topPad)
        .padding(.bottom, 1)
        .overlay(alignment: .leading) {
            TimelineRailOverlay(
                node: .thought(dotTop: Self.topPad + (Self.lineHeight - TimelineMetrics.dotSize) / 2))
        }
        .accessibilityValue(open ? "Expanded" : "Collapsed")
        .accessibilityIdentifier("thought-chip")
    }
}

/// Layout metrics and overflow folding for the compact single-line frameless-capsule
/// summary header (mirroring Desktop's `fit_summary_items` in
/// `crates/ui/src/transcript/chips.rs`), so narrow widths fold cleanly into `+N`
/// without wrapping or clipping mid-number.
enum SummaryHeaderMetrics {
    static let iconSize: CGFloat = 12
    static let sfSymbolPointSize: CGFloat = 11
    static let clusterIconGap: CGFloat = 2
    static let pairGap: CGFloat = 4
    static let pillHeight: CGFloat = 21
    static let pillCornerRadius: CGFloat = 6
    /// Shared frameless fill opacity for summary overview capsules and
    /// transcript history bars (tool chips, nested thought chips, Question/
    /// Permission, Saved to memory).
    static let pillFillAlpha: Double = 0.055
    /// Frameless danger wash for `ErrorChipView`.
    static let errorFillAlpha: Double = 0.09
    static let pillPadWithCount: CGFloat = 6.5
    static let pillPadIconOnly: CGFloat = 5
    static let itemGap: CGFloat = 5
    /// Subtle `·` dot separator width between main capsules and status/permission capsules.
    static let separatorWidth: CGFloat = 8
    /// Conservative width per tabular 11.5pt digit so narrow widths fold into
    /// `+N` before ever clipping mid-number.
    static let digitWidth: CGFloat = 7.5
    static let fallbackIconWidth: CGFloat = 16
    static let itemPad: CGFloat = 1

    static func digitCount(_ n: Int) -> Int {
        let value = abs(n)
        if value < 10 { return 1 }
        if value < 100 { return 2 }
        if value < 1000 { return 3 }
        return String(value).count
    }

    private static let iconWidthCache = OSAllocatedUnfairLock(initialState: [String: CGFloat]())

    static func singleIconWidth(iconId: String, isOutcome: Bool) -> CGFloat {
        if isOutcome {
            return iconSize
        }
        if let cached = iconWidthCache.withLock({ $0[iconId] }) {
            return cached
        }
        let symbol = ToolCatalogue.shared.icon(iconId).sfSymbol
        let config = UIImage.SymbolConfiguration(pointSize: sfSymbolPointSize, weight: .regular)
        let measured: CGFloat
        if let width = UIImage(systemName: symbol, withConfiguration: config)?.size.width {
            measured = max(iconSize, ceil(width))
        } else {
            measured = fallbackIconWidth
        }
        iconWidthCache.withLock { $0[iconId] = measured }
        return measured
    }

    static func itemWidth(_ item: ToolSummaryItem) -> CGFloat {
        let isOutcome = item.kind.outcome != nil
        let ids = item.icons.isEmpty ? [ToolSummary.icons.fallback] : item.icons
        let iconsWidth =
            ids.reduce(CGFloat(0)) { $0 + singleIconWidth(iconId: $1, isOutcome: isOutcome) }
            + CGFloat(max(0, ids.count - 1)) * clusterIconGap
        let showCount = item.count > 1
        let countWidth = showCount ? (pairGap + CGFloat(digitCount(item.count)) * digitWidth) : 0
        let padX = (showCount || ids.count > 1) ? pillPadWithCount : pillPadIconOnly
        return iconsWidth + countWidth + padX * 2 + itemPad
    }

    static func overflowWidth(hidden: Int) -> CGFloat {
        CGFloat(1 + digitCount(hidden)) * digitWidth + pillPadWithCount * 2 + itemPad
    }

    /// Subtle dot separator before the first status/permission capsule
    /// (`failed`, `outside`, `blocked`, `denied`) following a tools or thought capsule.
    static func needsSeparator(in items: [ToolSummaryItem], at index: Int) -> Bool {
        index > 0 && items[index].kind.isStatus && !items[index - 1].kind.isStatus
    }

    static func prefixWidth(
        _ items: [ToolSummaryItem],
        count: Int,
        measureItem: (ToolSummaryItem) -> CGFloat = itemWidth
    ) -> CGFloat {
        var width: CGFloat = 0
        for ix in 0..<min(count, items.count) {
            if ix > 0 {
                width += itemGap
                if needsSeparator(in: items, at: ix) {
                    width += separatorWidth + itemGap
                }
            }
            width += measureItem(items[ix])
        }
        return width
    }

    /// How many leading capsules fit cleanly within `availableWidth` (the strip's
    /// own width, excluding the chevron tile); trailing capsules fold into `+N`.
    static func fitCount(
        _ items: [ToolSummaryItem],
        availableWidth: CGFloat,
        measureItem: (ToolSummaryItem) -> CGFloat = itemWidth,
        measureOverflow: (Int) -> CGFloat = overflowWidth
    ) -> Int {
        if items.count <= 1 { return items.count }
        let avail = max(0, availableWidth)
        if prefixWidth(items, count: items.count, measureItem: measureItem) <= avail {
            return items.count
        }
        for k in stride(from: items.count - 1, through: 1, by: -1) {
            let hidden = items.count - k
            let needed =
                prefixWidth(items, count: k, measureItem: measureItem)
                + itemGap + measureOverflow(hidden)
            if needed <= avail {
                return k
            }
        }
        return 1
    }
}

/// Shared compact single-line frameless-capsule summary header for both
/// `ToolGroupView` and `.activity` work runs (desktop `summary_header` in
/// `crates/ui/src/transcript/comments.rs`). Preserves the 26pt row height and
/// exposes the full human-readable `summary` sentence to VoiceOver.
struct SummaryHeaderToggle: View {
    let open: Bool
    let summary: String
    let items: [ToolSummaryItem]
    let identifier: String
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textMuted)
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 18, height: 18)
                    .background(whiteAlpha(0.06), in: RoundedRectangle(cornerRadius: 5))
                SummaryHeaderStrip(items: items)
            }
            .frame(height: 26)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 6))
        .accessibilityLabel(summary)
        .accessibilityValue(open ? "Expanded" : "Collapsed")
        .accessibilityIdentifier(identifier)
    }
}

/// Single-line frameless-capsule strip that folds trailing capsules cleanly into
/// `+N` at narrow widths without wrapping or clipping mid-number.
struct SummaryHeaderStrip: View {
    let items: [ToolSummaryItem]
    /// Cached visible capsule count. Storing the discrete `fitCount` instead of
    /// raw container width avoids invalidating every tool-group row on docked
    /// panel width changes unless a row actually crosses a `+N` fold threshold.
    @State private var fittedCount: Int?

    /// Compact iPhone portrait strip width fallback before first layout
    /// measurement (375pt screen - 32pt row padding - 18pt chevron - 8pt gap).
    private static let fallbackWidth: CGFloat = 317

    var body: some View {
        let defaultShown =
            items.count <= 1
            ? items.count
            : SummaryHeaderMetrics.fitCount(items, availableWidth: Self.fallbackWidth)
        let shown = items.count <= 1 ? items.count : min(items.count, fittedCount ?? defaultShown)
        let visible = Array(items.prefix(shown))
        let hidden = items.count - shown

        HStack(spacing: SummaryHeaderMetrics.itemGap) {
            ForEach(Array(visible.enumerated()), id: \.offset) { ix, item in
                if SummaryHeaderMetrics.needsSeparator(in: visible, at: ix) {
                    Text("·")
                        .font(Theme.sans(11))
                        .foregroundStyle(Theme.textFaint.opacity(0.65))
                        .padding(.horizontal, 1.5)
                        .fixedSize()
                }
                itemPill(item)
            }
            if hidden > 0 {
                Text("+\(hidden)")
                    .font(Theme.sans(11.5, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textFaint)
                    .lineLimit(1)
                    .fixedSize()
                    .padding(.horizontal, SummaryHeaderMetrics.pillPadWithCount)
                    .frame(height: SummaryHeaderMetrics.pillHeight)
                    .background(
                        whiteAlpha(SummaryHeaderMetrics.pillFillAlpha),
                        in: RoundedRectangle(cornerRadius: SummaryHeaderMetrics.pillCornerRadius))
            }
        }
        .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
        .clipped()
        .onGeometryChange(for: Int.self) { proxy in
            guard items.count > 1, proxy.size.width > 0 else { return items.count }
            return SummaryHeaderMetrics.fitCount(items, availableWidth: proxy.size.width)
        } action: { nextShown in
            guard items.count > 1 else { return }
            if fittedCount != nextShown {
                fittedCount = nextShown
            }
        }
    }

    private func itemPill(_ item: ToolSummaryItem) -> some View {
        // Failures stay quiet in the header (individual chips carry Theme.danger);
        // `outside` takes Theme.warning matching `PermissionBadge` and desktop.
        let isOutside = item.kind == .outside
        let tint = isOutside ? Theme.warning : Theme.textMuted
        let iconTint = isOutside ? Theme.warning : Theme.textMuted.opacity(0.85)
        let showCount = item.count > 1
        let padX =
            (showCount || item.icons.count > 1)
            ? SummaryHeaderMetrics.pillPadWithCount
            : SummaryHeaderMetrics.pillPadIconOnly

        return HStack(spacing: SummaryHeaderMetrics.pairGap) {
            HStack(spacing: SummaryHeaderMetrics.clusterIconGap) {
                ForEach(Array(item.icons.enumerated()), id: \.offset) { _, iconId in
                    iconView(iconId: iconId, outcome: item.kind.outcome, tint: iconTint)
                }
            }
            if showCount {
                Text("\(item.count)")
                    .font(Theme.sans(11.5, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(tint)
                    .lineLimit(1)
                    .fixedSize()
            }
        }
        .padding(.horizontal, padX)
        .frame(height: SummaryHeaderMetrics.pillHeight)
        .background(
            whiteAlpha(SummaryHeaderMetrics.pillFillAlpha),
            in: RoundedRectangle(
                cornerRadius: SummaryHeaderMetrics.pillCornerRadius)
        )
        .fixedSize()
    }

    @ViewBuilder
    private func iconView(iconId: String, outcome: ToolPermission.Outcome?, tint: Color) -> some View {
        if let outcome {
            LineIconView(PermissionBadge.icon(outcome), size: SummaryHeaderMetrics.iconSize, color: tint)
        } else {
            Image(systemName: ToolCatalogue.shared.icon(iconId).sfSymbol)
                .font(.system(size: SummaryHeaderMetrics.sfSymbolPointSize, weight: .regular))
                .foregroundStyle(tint)
                .frame(
                    minWidth: SummaryHeaderMetrics.iconSize,
                    minHeight: SummaryHeaderMetrics.iconSize,
                    maxHeight: SummaryHeaderMetrics.iconSize)
        }
    }
}

/// Compact frameless-capsule toggle for a standalone reasoning part
/// (desktop `render_thought_toggle` in `crates/ui/src/transcript/comments.rs`):
/// matches `SummaryHeaderToggle` with a single lightbulb capsule (and a
/// running arc while streaming) while exposing `"Thought"` / `"Thinking…"` to
/// VoiceOver.
struct ThoughtHeaderToggle: View {
    let open: Bool
    let live: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textMuted)
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 18, height: 18)
                    .background(whiteAlpha(0.06), in: RoundedRectangle(cornerRadius: 5))
                HStack(spacing: SummaryHeaderMetrics.pairGap) {
                    Image(systemName: ToolCatalogue.shared.icon(ToolSummary.icons.thought).sfSymbol)
                        .font(.system(size: SummaryHeaderMetrics.sfSymbolPointSize, weight: .regular))
                        .foregroundStyle(Theme.textMuted.opacity(0.85))
                        .frame(
                            minWidth: SummaryHeaderMetrics.iconSize,
                            minHeight: SummaryHeaderMetrics.iconSize,
                            maxHeight: SummaryHeaderMetrics.iconSize)
                    if live {
                        RunningArcGlyph(size: SummaryHeaderMetrics.iconSize)
                    }
                }
                .padding(
                    .horizontal,
                    live ? SummaryHeaderMetrics.pillPadWithCount : SummaryHeaderMetrics.pillPadIconOnly
                )
                .frame(height: SummaryHeaderMetrics.pillHeight)
                .background(
                    whiteAlpha(SummaryHeaderMetrics.pillFillAlpha),
                    in: RoundedRectangle(cornerRadius: SummaryHeaderMetrics.pillCornerRadius)
                )
                .fixedSize()
                Spacer(minLength: 0)
            }
            .frame(height: 26)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 6))
        .accessibilityLabel(live ? "Thinking…" : "Thought")
        .accessibilityValue(open ? "Expanded" : "Collapsed")
        .accessibilityIdentifier("thought-toggle")
    }
}

/// The toggle over folded rows — a translation's original: a chevron tile and
/// a quiet label, styled like a tool group's header. Toggling refolds the
/// rows, which shows or hides the blocks below it.
struct FoldToggle: View {
    let open: Bool
    let closedLabel: String
    let openLabel: String
    let identifier: String
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textMuted)
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 18, height: 18)
                    .background(whiteAlpha(0.06), in: RoundedRectangle(cornerRadius: 5))
                Text(open ? openLabel : closedLabel)
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textMuted)
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .frame(height: 26)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 6))
        .accessibilityValue(open ? "Expanded" : "Collapsed")
        .accessibilityIdentifier(identifier)
    }
}

/// Compact frameless tool row anchored to the timeline rail (transcript.rs
/// `tool_chip` / `render_tool_chip`): transparent at rest, gaining a quiet
/// surface only when expanded or failed; nested script calls hang off the
/// caller's icon on secondary vertical rails.
struct ToolChipRow: View {
    let tool: ToolItem
    var open = false
    var toggle: () -> Void = {}
    /// Hears each measurement of whether the header shows its detail whole
    /// (tests).
    var onHeaderMeasured: (Bool) -> Void = { _ in }

    /// Whether the header shows its detail whole at this width, as measured
    /// (tool_kept.rs `header_whole`); nil until its first layout.
    @State private var measuredWhole: Bool?
    /// The width the header gives its detail, and the detail's own width.
    @State private var detailWidth: CGFloat = 0
    @State private var detailIdealWidth: CGFloat = 0

    /// Whether the header shows its detail uncut: the measurement, or before
    /// the first layout the phone width class's budget (`kept.headerChars`).
    private var headerWhole: Bool {
        measuredWhole ?? tool.call.headerWhole(widthClass: ToolCatalogue.Kept.compactHeader)
    }

    private func measured() {
        guard detailIdealWidth > 0 else { return }
        let whole = detailIdealWidth <= detailWidth + 0.5
        if measuredWhole != whole { measuredWhole = whole }
        onHeaderMeasured(whole)
    }

    /// One nesting level's indent, so each nested rail lands centered under its
    /// caller's 16pt icon and the nested card keeps the same 10.5pt gap past it.
    static let nestedIndent: CGFloat = 27
    /// Past a few levels the indent stops helping and starts eating the row.
    static let maxIndentLevels = 3
    /// A depth-0 chip's icon center (tool leading 20 + header padding 8 + half
    /// the 16pt icon), less half the 1pt rail.
    private static let firstNestedRailX: CGFloat = 35.5
    private static let headerHeight: CGFloat = 28
    private static let verticalPad: CGFloat = 1

    private var levels: Int { min(tool.depth, Self.maxIndentLevels) }
    private var cardRadius: CGFloat { open ? 8 : 7 }
    private var detailFont: Font { tool.call.chipDetailIsCode ? Theme.mono(11) : Theme.sans(12) }

    private var cardBackground: Color {
        open ? whiteAlpha(TimelineMetrics.openSurfaceAlpha) : .clear
    }

    private var expandableAccessibilityValue: String {
        let fold = open ? "Expanded" : "Collapsed"
        return tool.status == .completed ? "\(fold), Completed" : fold
    }

    var body: some View {
        let script = tool.call.script.flatMap(RenderToolCall.scriptBody)
        card(script: script)
            .padding(.leading, TimelineMetrics.toolLeading + CGFloat(levels) * Self.nestedIndent)
            .padding(.vertical, Self.verticalPad)
            .overlay(alignment: .leading) { rails }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("tool-row")
    }

    private func card(script: (code: String, truncatedBy: Int)?) -> some View {
        // A line the header shows whole is not repeated below it; one the
        // header cuts at this width is (a phone's header holds far fewer
        // chars than the desktop's).
        let opensOntoKeptInput = tool.call.opensOntoKeptInput(headerWhole: headerWhole)
        let opensOntoTypedText = tool.call.opensOntoTypedText(headerWhole: headerWhole)
        return VStack(alignment: .leading, spacing: 0) {
            if script != nil {
                Button(action: toggle) { header(expandable: true) }
                    .buttonStyle(PressWashButtonStyle(cornerRadius: cardRadius))
                    .accessibilityValue(expandableAccessibilityValue)
                    .accessibilityHint(open ? "Hides the script" : "Shows the script")
                    .accessibilityIdentifier("script-chip")
            } else if opensOntoKeptInput || opensOntoTypedText {
                Button(action: toggle) { header(expandable: true) }
                    .buttonStyle(PressWashButtonStyle(cornerRadius: cardRadius))
                    .accessibilityValue(expandableAccessibilityValue)
                    .accessibilityHint(open ? "Hides the details" : "Shows the details")
                    .accessibilityIdentifier("tool-chip")
            } else {
                nonExpandableHeader
            }
            if open, let script {
                Rectangle().fill(whiteAlpha(0.05)).frame(height: 1)
                // transcript.rs detail_body: tool bodies run a size under
                // Markdown code (11.5 on 18pt lines).
                HighlightedCodeView(language: "javascript", code: script.code, size: 11.5)
                if script.truncatedBy > 0 {
                    Text("… \(script.truncatedBy) more lines")
                        .font(Theme.sans(11))
                        .foregroundStyle(Theme.textFaint)
                        .padding(.horizontal, MD.codePaddingX)
                        .padding(.bottom, MD.codePaddingY)
                }
            } else if open, opensOntoKeptInput {
                Rectangle().fill(whiteAlpha(0.05)).frame(height: 1)
                KeptInputBody(lines: tool.call.shownLines(headerWhole: headerWhole))
            } else if open, opensOntoTypedText, let text = tool.call.typedText {
                Rectangle().fill(whiteAlpha(0.05)).frame(height: 1)
                TypedInputBody(text: text)
            }
        }
        .background(cardBackground)
        .clipShape(RoundedRectangle(cornerRadius: cardRadius))
    }

    @ViewBuilder
    private var nonExpandableHeader: some View {
        if tool.status == .completed {
            header(expandable: false)
                .accessibilityElement(children: .combine)
                .accessibilityValue("Completed")
        } else {
            header(expandable: false)
                .accessibilityElement(children: .combine)
        }
    }

    /// A call permission control held back did not fail: it reads calm,
    /// and its badge says what happened.
    private var failed: Bool { tool.isError && !tool.held }

    private func header(expandable: Bool) -> some View {
        HStack(spacing: 6) {
            if failed {
                ToolStatusIcon(status: .failed)
            } else if let permission = tool.permission {
                PermissionBadge(permission: permission)
            } else {
                Image(systemName: tool.call.chipSymbol)
                    .font(.system(size: 10.5))
                    .foregroundStyle(open ? Theme.textMuted : Theme.textFaint)
                    .frame(width: 16, height: 16)
            }
            Text(tool.call.chipLabel)
                .font(Theme.sans(12, weight: .medium))
                .foregroundStyle(failed ? Theme.danger : Theme.textMuted)
            Text(tool.call.chipDetail)
                .font(detailFont)
                .foregroundStyle(failed ? Theme.danger : Theme.text.opacity(tool.call.chipDetailIsCode ? 0.80 : 0.85))
                .lineLimit(1)
                .truncationMode(.middle)
                .layoutPriority(-1)
                // Whether the line limit cut the detail: the width it got
                // against the detail's own (an unseen uncut copy).
                .onGeometryChange(for: CGFloat.self) {
                    $0.size.width
                } action: {
                    detailWidth = $0
                    measured()
                }
                .background(alignment: .leading) {
                    Text(tool.call.chipDetail)
                        .font(detailFont)
                        .lineLimit(1)
                        .fixedSize()
                        .hidden()
                        .accessibilityHidden(true)
                        .onGeometryChange(for: CGFloat.self) {
                            $0.size.width
                        } action: {
                            detailIdealWidth = $0
                            measured()
                        }
                }
            Spacer(minLength: 0)
            if let image = tool.call.imagePath, tool.status == .completed {
                ImageThumbnail(src: image)
            }
            if tool.status == .running || tool.status == .started {
                ToolStatusIcon(status: tool.status)
            }
            if expandable {
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textFaint.opacity(open ? 0.85 : 0.4))
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 16, height: 16)
            }
        }
        .padding(.horizontal, 8)
        .frame(height: Self.headerHeight)
        .contentShape(Rectangle())
    }

    /// Primary timeline rail (with a solid muted dot while running) plus one
    /// secondary vertical rail per nesting level, each the row's full height.
    private var rails: some View {
        let runningNode: TimelineNodeKind? =
            tool.status == .running
            ? .running(dotTop: Self.verticalPad + (Self.headerHeight - TimelineMetrics.dotSize) / 2)
            : nil
        return ZStack(alignment: .topLeading) {
            TimelineRailOverlay(node: runningNode)
            ForEach(0..<levels, id: \.self) { level in
                Rectangle()
                    .fill(whiteAlpha(TimelineMetrics.railAlpha))
                    .frame(width: 1)
                    .frame(maxHeight: .infinity)
                    .padding(.leading, Self.firstNestedRailX + CGFloat(level) * Self.nestedIndent)
            }
        }
        .allowsHitTesting(false)
    }
}

/// transcript.rs `call_block` for an MCP or extension call: the fields the
/// doc kept of its input, each under its label (the tool catalogue's, the
/// desktop's), or the catalogue's calm line when it kept nothing.
struct KeptInputBody: View {
    let lines: [KeptLine]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if lines.isEmpty {
                Text(RenderToolCall.keptNoneLine)
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textFaint)
            }
            ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                VStack(alignment: .leading, spacing: 1) {
                    Text(line.label)
                        .font(Theme.sans(11))
                        .foregroundStyle(Theme.textMuted)
                    Text(line.text)
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.text.opacity(0.85))
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityElement(children: .combine)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .accessibilityIdentifier("tool-kept-input")
    }
}

/// A typed call's expanded text (`RenderToolCall.typedText`): the command,
/// path, pattern or plan it ran, in the tool bodies' code face (desktop
/// `ToolDetail::Output`), at most `maxLines` lines with how many more.
struct TypedInputBody: View {
    let text: String
    /// rows/tools.rs `OUTPUT_DETAIL_MAX_LINES`.
    static let maxLines = 24

    var body: some View {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
            .drop(while: { $0.trimmingCharacters(in: .whitespaces).isEmpty })
        let shown = lines.prefix(Self.maxLines).joined(separator: "\n")
        VStack(alignment: .leading, spacing: 4) {
            Text(shown.trimmingCharacters(in: .newlines))
                .font(Theme.mono(11.5))
                .foregroundStyle(Theme.text.opacity(0.85))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            if lines.count > Self.maxLines {
                Text("… \(lines.count - Self.maxLines) more lines")
                    .font(Theme.sans(11))
                    .foregroundStyle(Theme.textFaint)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .accessibilityIdentifier("tool-typed-input")
    }
}

/// transcript.rs `tool_status_icon`: a check once the call completed, a
/// cross when it failed, and an arc turning while it runs (held still under
/// Reduce Motion). The desktop's own glyphs (icons/check.svg, cross.svg,
/// spinner.svg), 12pt in the 18pt slot the chip's other icons use.
struct ToolStatusIcon: View {
    let status: ToolStatus

    /// One spinner turn. Linear, so the arc never appears to stall.
    static let spinPeriod: TimeInterval = 0.9
    private static let size: CGFloat = 12

    var body: some View {
        glyph
            .frame(width: status == .started ? nil : 16, height: 16)
            .accessibilityElement()
            .accessibilityLabel(label)
            .accessibilityIdentifier("tool-status")
    }

    @ViewBuilder
    private var glyph: some View {
        switch status {
        case .completed:
            stroked(StatusGlyph(data: "M3.5 8.5l3 3 6-7"), Theme.success)
        case .failed:
            stroked(StatusGlyph(data: "m4.5 4.5 7 7m0-7-7 7"), Theme.danger)
        case .held:
            stroked(StatusGlyph(data: "m4.5 4.5 7 7m0-7-7 7"), Theme.textMuted)
        case .started:
            Text("Started").font(Theme.sans(11)).foregroundStyle(Theme.textMuted).fixedSize()
        case .running:
            RunningArcGlyph(size: Self.size)
        }
    }

    /// The icons' 1.6/16 stroke, round-capped.
    private func stroked(_ glyph: StatusGlyph, _ color: Color) -> some View {
        glyph
            .stroke(color, style: StrokeStyle(lineWidth: 1.6 * Self.size / 16, lineCap: .round, lineJoin: .round))
            .frame(width: Self.size, height: Self.size)
    }

    private var label: String {
        switch status {
        case .running: return "Running"
        case .completed: return "Completed"
        case .failed: return "Failed"
        case .held: return "Held by permissions"
        case .started: return "Started in the background"
        }
    }
}

/// The desktop's rotating status arc (`loaders::status_arc`), shared by
/// `ToolStatusIcon` and live `ThoughtHeaderToggle` capsules (held still under
/// Reduce Motion). Drawn in `Canvas` to avoid per-frame SVG path parsing.
struct RunningArcGlyph: View {
    var size: CGFloat = 12

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.pauseSpinnerAnimations) private var pauseSpinnerAnimations
    @Environment(\.panelSpinnerPauseGate) private var panelSpinnerPauseGate

    var body: some View {
        let paused = reduceMotion || pauseSpinnerAnimations || (panelSpinnerPauseGate?.isPaused == true)
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: paused)) { timeline in
            let turns =
                paused ? 0 : timeline.date.timeIntervalSinceReferenceDate / ToolStatusIcon.spinPeriod
            let startDeg = (turns.truncatingRemainder(dividingBy: 1) * 360) - 90
            Canvas { context, canvas in
                let side = min(canvas.width, canvas.height)
                let strokeWidth = 1.6 * side / 16
                let radius = (5.5 / 16) * side
                guard radius > 0 else { return }
                let center = CGPoint(x: canvas.width / 2, y: canvas.height / 2)
                let style = StrokeStyle(lineWidth: strokeWidth, lineCap: .round, lineJoin: .round)

                var track = Path()
                track.addEllipse(
                    in: CGRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2))
                context.stroke(track, with: .color(Theme.textMuted.opacity(0.25)), style: style)

                var arc = Path()
                arc.addArc(
                    center: center,
                    radius: radius,
                    startAngle: .degrees(startDeg),
                    endAngle: .degrees(startDeg + 90),
                    clockwise: false)
                context.stroke(arc, with: .color(Theme.textMuted), style: style)
            }
        }
        .frame(width: size, height: size)
    }
}

/// A glyph in the desktop icons' 16×16 viewbox, scaled to its frame.
struct StatusGlyph: Shape {
    var data: String?
    /// The spinner's track: the full circle its arc runs along.
    var track = false

    func path(in rect: CGRect) -> Path {
        var path = data.map { SVGPathParser.path(from: $0) } ?? Path()
        if track { path.addEllipse(in: CGRect(x: 2.5, y: 2.5, width: 11, height: 11)) }
        let scale = min(rect.width, rect.height) / 16
        let dx = rect.minX + (rect.width - 16 * scale) / 2
        let dy = rect.minY + (rect.height - 16 * scale) / 2
        return path.applying(
            CGAffineTransform(scaleX: scale, y: scale)
                .concatenating(CGAffineTransform(translationX: dx, y: dy)))
    }
}

// MARK: - Chips (transcript.rs ErrorChip / InputChip)

/// The quiet rule that closes a stopped turn: its word, then a hairline to
/// the column's edge, in neutral ink (desktop `worked_rule`).
struct EndMarkRule: View {
    let label: String

    var body: some View {
        HStack(spacing: 8) {
            Text(label)
                .font(Theme.sans(12))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(1)
            Rectangle()
                .fill(Theme.textMuted.opacity(0.25))
                .frame(height: 1)
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("turn-end-mark")
    }
}

struct ErrorChipView: View {
    let message: String

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle")
                .font(.system(size: 10))
                .foregroundStyle(Theme.dangerSoft.opacity(0.8))
                .frame(width: 20, height: 20)
                .background(Theme.danger.opacity(0.12), in: RoundedRectangle(cornerRadius: 6))
            Text("Error")
                .font(Theme.sans(12, weight: .medium))
                .foregroundStyle(Theme.text)
            Text(message)
                .font(Theme.sans(12))
                .foregroundStyle(Theme.text.opacity(0.8))
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 8)
        .frame(height: 34)
        .background(Theme.danger.opacity(SummaryHeaderMetrics.errorFillAlpha), in: RoundedRectangle(cornerRadius: 10))
    }
}

struct InputChipView: View {
    let header: String
    let resolved: Bool
    /// A permission prompt with no call to file it under: a shield and
    /// "Permission", never "Question".
    var permission = false
    var answers: [InputAnswerPair] = []

    @State private var open = false

    private var summaryAnswer: String? {
        guard resolved, let first = answers.first else { return nil }
        if answers.count > 1 {
            return "\(first.answer) · +\(answers.count - 1)"
        }
        return first.answer
    }

    private var expandable: Bool {
        resolved && !answers.isEmpty
    }

    var body: some View {
        // Neutral throughout — resolution never recolors.
        VStack(alignment: .leading, spacing: 0) {
            if expandable {
                Button {
                    withAnimation(.easeInOut(duration: 0.16)) { open.toggle() }
                } label: {
                    headerRow
                }
                .buttonStyle(PressWashButtonStyle(cornerRadius: 10))
                .accessibilityValue(open ? "Expanded" : "Collapsed")
                .accessibilityIdentifier("input-chip")
            } else {
                headerRow
            }
            if open, expandable {
                Rectangle().fill(whiteAlpha(0.06)).frame(height: 1)
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(answers.enumerated()), id: \.offset) { _, pair in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(pair.question)
                                .font(Theme.sans(11.5))
                                .foregroundStyle(Theme.textMuted)
                                .fixedSize(horizontal: false, vertical: true)
                            Text(pair.answer)
                                .font(Theme.sans(12, weight: .medium))
                                .foregroundStyle(Theme.text)
                                .textSelection(.enabled)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
            }
        }
        .background(whiteAlpha(SummaryHeaderMetrics.pillFillAlpha), in: RoundedRectangle(cornerRadius: 10))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private var headerRow: some View {
        HStack(spacing: 8) {
            Group {
                if permission {
                    LineIconView(.shieldCheck, size: 12, color: Theme.textMuted)
                } else {
                    Image(systemName: "bubble.left.and.text.bubble.right")
                        .font(.system(size: 10))
                        .foregroundStyle(Theme.textMuted)
                }
            }
            .frame(width: 20, height: 20)
            .background(whiteAlpha(0.09), in: RoundedRectangle(cornerRadius: 6))
            Text(permission ? "Permission" : "Question")
                .font(Theme.sans(12, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .fixedSize()
            Text(resolved ? (header == "Your input" ? "Answered" : header) : "Awaiting your answer…")
                .font(Theme.sans(12))
                .foregroundStyle(summaryAnswer != nil ? Theme.text.opacity(0.68) : Theme.text.opacity(0.9))
                .lineLimit(1)
                .layoutPriority(-1)
            Spacer(minLength: 0)
            if let answer = summaryAnswer {
                Text(answer)
                    .font(Theme.sans(11.5, weight: .medium))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .padding(.horizontal, 8)
                    .frame(height: 22)
                    .background(whiteAlpha(0.065), in: RoundedRectangle(cornerRadius: 6))
            }
            if expandable {
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textFaint.opacity(open ? 0.85 : 0.45))
                    .rotationEffect(.degrees(open ? 90 : 0))
                    .frame(width: 16, height: 16)
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 34)
        .contentShape(Rectangle())
    }
}

// MARK: - Permission badge (transcript render.rs `permission_badge`)

/// Leading 16pt permission shield icon: running outside the sandbox takes
/// `Theme.warning`, other outcomes stay muted; VoiceOver keeps the full
/// semantic text from `PermissionBadge.text(_:)`.
struct PermissionBadge: View {
    let permission: ToolPermission

    var body: some View {
        let tint = permission.outcome == .outside ? Theme.warning : Theme.textMuted
        LineIconView(Self.icon(permission.outcome), size: 12, color: tint)
            .frame(width: 16, height: 16)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Self.text(permission))
            .accessibilityIdentifier("permission-badge")
    }

    /// render.rs `permission_badge_icon`.
    static func icon(_ outcome: ToolPermission.Outcome) -> LineIcon {
        switch outcome {
        case .outside: return .shieldOut
        case .blocked: return .shieldKeyhole
        case .denied: return .shieldCross
        case .allowed: return .shieldCheck
        }
    }

    /// render.rs `permission_badge_text`.
    static func text(_ permission: ToolPermission) -> String {
        switch (permission.outcome, permission.scope) {
        case (.outside, .once): return "Outside the sandbox · once"
        case (.outside, .chat): return "Outside the sandbox · this chat"
        case (.outside, .always): return "Outside the sandbox · always"
        case (.outside, _): return "Outside the sandbox"
        case (.blocked, _): return "Blocked by the sandbox"
        case (.denied, _): return "Denied"
        case (.allowed, .once): return "Allowed once"
        case (.allowed, .chat): return "Allowed for this chat"
        case (.allowed, .always): return "Always allowed"
        case (.allowed, .rule): return "Allowed earlier"
        case (.allowed, nil): return "Allowed"
        }
    }
}
