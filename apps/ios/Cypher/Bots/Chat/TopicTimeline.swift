// A workspace chat as one timeline (docs/design/workspace-segments.md
// §8.2): above the current topic's first message, its earlier topics as
// folded cards (oldest at the top) with a divider before each topic after
// the first. The cards come from the `botSegments` rows alone, so they show
// with nothing loaded; **Show conversation** loads that topic's sealed doc
// once (TopicDocCache) and reads it, read-only, on a page of its own. The
// divider's "What the agent started with" asks the host for the frozen
// digest the first time it opens.
//
// Neutral ink only: no accent colour for cards, dividers or counts; native
// disclosure and menu styles.

import SwiftUI

/// What the transcript draws above a workspace's current topic, and what
/// its cards can do.
struct TopicLeadContext {
    var items: [TopicLeadItem]
    /// Show conversation.
    var open: (BotSegment) -> Void
    /// "3 decisions": the Decisions page for that topic.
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

/// An earlier topic, folded: its title, when and how long, its summary in
/// three lines (a tap shows it all), and the way into its conversation.
struct TopicCardView: View {
    let card: TopicCardModel
    let lead: TopicLeadContext
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(card.title)
                    .font(Theme.sans(14, weight: .medium))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer(minLength: 0)
                if card.fallback {
                    Menu {
                        Button("Summarize Again", systemImage: "arrow.clockwise") { lead.retry(card.id) }
                    } label: {
                        Image(systemName: "ellipsis")
                            .foregroundStyle(Theme.textMuted)
                            .frame(width: 28, height: 22)
                    }
                    .accessibilityLabel("Topic menu")
                }
            }
            Text(facts)
                .font(Theme.sans(12))
                .foregroundStyle(Theme.textFaint)
                .lineLimit(1)
            if let summary = card.summary {
                Text(summary)
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textMuted)
                    .lineLimit(expanded ? nil : 3)
                    .onTapGesture { expanded.toggle() }
                    .accessibilityAddTraits(.isButton)
                    .accessibilityHint(expanded ? "Shows less" : "Shows the whole summary")
            } else if card.summarizing {
                Text("Summarizing…")
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.textFaint)
            }
            HStack(spacing: 16) {
                Button("Show conversation") { lead.open(card.segment) }
                    .accessibilityIdentifier("topic-show-\(card.id)")
                if card.decisions > 0 {
                    Button(topicDecisionsLabel(card.decisions)) {
                        lead.decisions(card.id)
                    }
                }
            }
            .font(Theme.sans(13, weight: .medium))
            .foregroundStyle(Theme.text)
            .buttonStyle(.borderless)
            .padding(.top, 2)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("topic-card-\(card.id)")
    }

    private var facts: String {
        ([card.when] + (card.size.map { [$0] } ?? [])).filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

/// The hairline before a topic: when it started and why, and the digest
/// its agent started with, folded.
struct TopicDividerView: View {
    let divider: TopicDividerModel
    let lead: TopicLeadContext
    @State private var expanded = false
    @State private var digest: Result<String?, Error>?

    var body: some View {
        VStack(spacing: 4) {
            HStack(spacing: 8) {
                rule
                VStack(spacing: 1) {
                    Text(divider.label)
                        .font(Theme.sans(11.5))
                        .foregroundStyle(Theme.textMuted)
                    if let reason = divider.reason {
                        Text(reason)
                            .font(Theme.sans(11))
                            .foregroundStyle(Theme.textFaint)
                    }
                }
                .fixedSize()
                rule
            }
            .accessibilityElement(children: .combine)
            if let chatId = divider.digestChatId {
                DisclosureGroup(isExpanded: $expanded) {
                    Text(digestText)
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.textMuted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(Theme.text.opacity(0.04), in: RoundedRectangle(cornerRadius: 10))
                        .textSelection(.enabled)
                } label: {
                    Text("What the agent started with")
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.textFaint)
                }
                .tint(Theme.textFaint)
                .task(id: expanded) {
                    guard expanded, digest == nil else { return }
                    do {
                        digest = .success(try await lead.digest(chatId))
                    } catch {
                        digest = .failure(error)
                    }
                }
            }
        }
        .padding(.vertical, 4)
        .accessibilityIdentifier("topic-divider-\(divider.segmentId)")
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
