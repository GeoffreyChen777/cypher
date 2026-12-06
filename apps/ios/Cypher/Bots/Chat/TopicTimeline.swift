// A workspace chat as one timeline (docs/design/workspace-segments.md
// §8.2): above the current topic's first message, its earlier topics as
// quiet cards (oldest at the top) with a divider before each topic after
// the first. A card rests on its date, its title, two lines of its summary
// and the owner's decisions; a tap opens the rest in place. The cards come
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

/// What the transcript draws above a workspace's current topic, and what
/// its cards can do.
struct TopicLeadContext {
    var items: [TopicLeadItem]
    /// Show the topic's conversation, read-only.
    var open: (BotSegment) -> Void
    /// "+2 more": the Decisions page for that topic, where all of them are.
    var decisions: (String) -> Void
    /// "Summarize again" on a fallback summary.
    var retry: (String) -> Void
    /// The frozen digest of a topic's chat (nil: none), from its host.
    var digest: (String) async throws -> String?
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
/// sentence, and the owner's decisions themselves behind a hairline. A tap
/// opens the card in place — the whole summary, each decision's verbatim
/// words, and what the topic was made of. The icon at its trailing edge
/// opens the conversation.
struct TopicCardView: View {
    let card: TopicCardModel
    let lead: TopicLeadContext
    @State private var expanded = false
    @ScaledMetric(relativeTo: .footnote) private var indent: CGFloat = 14

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            head
            summary
            if !card.shownDecisions.isEmpty {
                Rectangle().fill(Theme.border).frame(height: 0.5)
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

    /// Two lines of the summary at rest, all of it once open.
    @ViewBuilder private var summary: some View {
        if let abstract = card.abstract {
            Text(expanded ? (card.summary ?? abstract) : abstract)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(expanded ? nil : 2)
                .fixedSize(horizontal: false, vertical: true)
        } else if card.summarizing {
            Text("Summarizing…")
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textFaint)
        }
    }

    /// The decisions themselves — the one thing on the card that lasts.
    private var decisions: some View {
        VStack(alignment: .leading, spacing: expanded ? 10 : 5) {
            ForEach(card.shownDecisions) { decision in
                decisionRow(decision)
            }
            if card.moreDecisions > 0 {
                Button {
                    lead.decisions(card.id)
                } label: {
                    Text("+\(card.moreDecisions) more")
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                }
                .buttonStyle(.plain)
                .padding(.leading, indent)
                .accessibilityIdentifier("topic-decisions-\(card.id)")
            }
        }
    }

    /// One decision: a quiet mark and what it says; open, the owner's own
    /// words behind a thin rule.
    private func decisionRow(_ decision: TopicDecision) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text("◆")
                    .font(Theme.sans(9, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .accessibilityHidden(true)
                Text(decision.shownText)
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if expanded, !decision.words.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                Text(decision.words)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.leading, 8)
                    .overlay(alignment: .leading) {
                        Rectangle().fill(Theme.border).frame(width: 1.5)
                    }
                    .padding(.leading, indent)
            }
        }
        .accessibilityElement(children: .combine)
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
    let botId: String
    let segmentId: String
    var entryId: String?

    @State private var store: SessionStore?
    @State private var failure: String?
    @State private var scroll = ScrollState()

    var body: some View {
        let segment = model.botRecords.segments.first { $0.id == segmentId && $0.botId == botId }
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
                                    scroll.insetTopGlobalY = new
                                    scroll.insetTopChangedAt = Date().timeIntervalSinceReferenceDate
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
        .background(Theme.bg.ignoresSafeArea())
        .environment(\.commentDrafts, nil)
        .environment(\.transcriptSelectionActions, nil)
        .environment(\.transcriptMessageActions, nil)
        .environment(\.openWorkspace, nil)
        .environment(\.fileReferenceContext, nil)
        .environment(\.fileReferenceSnippet, nil)
        .navigationTitle(segment?.cardTitle ?? "Topic")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: segmentId) { await load(segment) }
    }

    private func load(_ segment: BotSegment?) async {
        guard store == nil else { return }
        let chatId = segment?.chatId ?? Topics.doc(of: segmentId)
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
