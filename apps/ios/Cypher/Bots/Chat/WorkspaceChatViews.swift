// The pieces the session screen adds in a workspace chat: its title (the
// workspace's avatar and name), the status row's "2 need you" capsule and
// pause / offline line, the shortcut chips over the composer, the start
// screen a new workspace opens on, and the banner over a hidden thread.

import SwiftUI

/// The navigation title: avatar, name, and active topic (or "Workspace · <device>").
struct WorkspaceTitle: View {
    let bot: Bot
    let device: String
    /// The mark of the workspace's chat (its current topic) in its header
    /// (`EncryptionBadge.forHeader`).
    var encryption = EncryptionBadge.none
    /// Optional focused open topic title (shown on compact phone).
    var topicTitle: String? = nil

    var body: some View {
        HStack(spacing: 8) {
            BotGlyph(bot: bot, size: 20)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 2) {
                    Text(bot.name)
                        .font(Theme.sans(13, weight: .medium))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    EncryptedHeaderMark(badge: encryption, host: device)
                }
                if let topicTitle, !topicTitle.isEmpty {
                    Text(singleLine(topicTitle))
                        .font(Theme.sans(10.5))
                        .foregroundStyle(Theme.textMuted.opacity(0.75))
                        .lineLimit(1)
                        .truncationMode(.tail)
                } else {
                    Text("Workspace · \(device)")
                        .font(Theme.sans(10.5))
                        .foregroundStyle(Theme.textMuted.opacity(0.6))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}

/// The workspace's part of the status row: what needs you, as an amber
/// capsule that opens Needs you, and a quiet line only when something is
/// off (paused, with Resume; its device offline).
struct WorkspaceStatusAccessory: View {
    let bot: Bot
    let needs: Int
    let hostOnline: Bool
    let device: String
    let openNeeds: () -> Void
    let resume: () -> Void

    var body: some View {
        HStack(spacing: 8) {
            if bot.paused {
                HStack(spacing: 6) {
                    Image(systemName: "pause.fill")
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(Theme.warning)
                    Text("\(bot.name) is paused")
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                    Button("Resume", action: resume)
                        .font(Theme.sans(12, weight: .semibold))
                        .foregroundStyle(Theme.text)
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("workspace-resume")
                }
                .modifier(StatusCapsule())
            } else if !hostOnline {
                HStack(spacing: 6) {
                    Image(systemName: "icloud.slash")
                        .font(.system(size: 10, weight: .semibold))
                    Text("\(device) is offline")
                        .font(Theme.sans(12))
                        .lineLimit(1)
                }
                .foregroundStyle(Theme.textMuted)
                .modifier(StatusCapsule())
            }
            if needs > 0 {
                Button(action: openNeeds) {
                    HStack(spacing: 6) {
                        Circle().fill(Theme.warning).frame(width: 6, height: 6)
                        Text(WorkspaceChatText.needsYou(needs))
                            .font(Theme.sans(12, weight: .medium))
                            .foregroundStyle(Theme.warning)
                            .lineLimit(1)
                            .fixedSize()
                    }
                    .modifier(StatusCapsule(interactive: true))
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityHint("Opens what needs you")
                .accessibilityIdentifier("workspace-needs-you")
            }
        }
    }
}

/// One confirmation for the chat strip, sidebar and workspace overview.
/// Capture the request the owner saw, including any optional blanks.
struct ShortcutSendConfirmation: ViewModifier {
    @Binding var pending: BotShortcut?
    let send: (BotShortcut, String) -> Void
    @State private var input = ""

    func body(content: Content) -> some View {
        content
            .alert(
                pending.map { "Send “\($0.label)”?" } ?? "Send shortcut?",
                isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
                presenting: pending
            ) { shortcut in
                if shortcut.wantsInput {
                    TextField(shortcut.request(with: "").isEmpty ? "Text" : "Optional text", text: $input)
                }
                Button("Cancel", role: .cancel) {}
                Button("Send") { send(shortcut, shortcut.request(with: input)) }
                    .disabled(shortcut.request(with: input).isEmpty)
            } message: { shortcut in
                Text(verbatim: shortcut.request)
            }
            .onChange(of: pending?.id) {
                if pending == nil { input = "" }
            }
    }
}

/// Shortcuts over the composer: tap to review and confirm (the draft stays).
/// Long press moves or deletes a shortcut. Only the agent makes shortcuts.
struct ShortcutBar: View {
    let shortcuts: [BotShortcut]
    /// Sends a request; false when it couldn't be queued.
    let send: (String) -> Bool
    let reorder: ([String]) -> Void
    let delete: (BotShortcut) -> Void

    @State private var asking: BotShortcut?
    /// The chip whose request just went out: its check, briefly.
    @State private var sent: String?
    @State private var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(shortcuts) { chip($0) }
                }
            }
            .contentMargins(.horizontal, 16, for: .scrollContent)
            .scrollClipDisabled()
            // Keep vertical room for glass chip shadows while fading cleanly at
            // the trailing edge so chips never bleed into Duo's Vertical Bar.
            .mask {
                HStack(spacing: 0) {
                    Color.black
                    LinearGradient(colors: [.black, .black.opacity(0)], startPoint: .leading, endPoint: .trailing)
                        .frame(width: 14)
                }
                .padding(.vertical, -16)
            }
            if let failure {
                Text(failure)
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 20)
                    .onTapGesture { self.failure = nil }
            }
        }
        .modifier(ShortcutSendConfirmation(pending: $asking, send: fire))
        .accessibilityIdentifier("workspace-shortcuts")
    }

    private func chip(_ shortcut: BotShortcut) -> some View {
        let ids = shortcuts.map(\.id)
        let done = sent == shortcut.id
        return Button {
            asking = shortcut
        } label: {
            Label {
                Text(shortcut.label).lineLimit(1)
            } icon: {
                Image(systemName: done ? "checkmark" : BotStyle.shortcutSymbol(shortcut.icon))
                    .contentTransition(.symbolEffect(.replace))
            }
            .font(Theme.sans(13, weight: .medium, relativeTo: .subheadline))
            .foregroundStyle(Theme.text)
        }
        .buttonStyle(.glass)
        .contextMenu {
            if let left = WorkspaceChatText.moved(ids, shortcut.id, by: -1) {
                Button("Move Left", systemImage: "arrow.left") { reorder(left) }
            }
            if let right = WorkspaceChatText.moved(ids, shortcut.id, by: 1) {
                Button("Move Right", systemImage: "arrow.right") { reorder(right) }
            }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) { delete(shortcut) }
        }
        .accessibilityHint("Shows the request for confirmation before sending")
        .accessibilityIdentifier("shortcut-\(shortcut.id)")
    }

    private func fire(_ shortcut: BotShortcut, request: String) {
        guard send(request) else {
            failure = "Couldn't send \(shortcut.label). Please retry."
            return
        }
        failure = nil
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        withAnimation(Motion.fadeQuick) { sent = shortcut.id }
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.6))
            if sent == shortcut.id { withAnimation(Motion.fadeQuick) { sent = nil } }
        }
    }
}

/// A new workspace's start screen: who it is, what it can see, and
/// questions to start with (a tap asks one).
struct WorkspaceStartView: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let bot: Bot
    let device: String
    let access: String
    let suggestions: [(symbol: String, text: String)]
    let ask: (String) -> Void
    let openSettings: () -> Void

    var body: some View {
        ScrollView {
            VStack(spacing: 0) {
                BotAvatar(bot: bot, size: 64)
                Text("Ask \(bot.name)")
                    .font(Theme.sans(22, weight: .semibold, relativeTo: .title2))
                    .foregroundStyle(Theme.text)
                    .multilineTextAlignment(.center)
                    .padding(.top, 14)
                Text("\(WorkspaceChatText.role(bot.capabilities)) · runs on \(device)")
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                    .multilineTextAlignment(.center)
                    .padding(.top, 4)
                Label(access, systemImage: "checkmark.shield")
                    .font(Theme.sans(12.5, relativeTo: .footnote))
                    .foregroundStyle(Theme.textFaint)
                    .multilineTextAlignment(.center)
                    .padding(.top, 8)
                    .accessibilityIdentifier("workspace-access")
                if WorkspaceChatText.hasAccess(bot) {
                    // Two columns, one at the largest text sizes.
                    let columns = Array(
                        repeating: GridItem(.flexible(), spacing: 8), count: typeSize.isAccessibilitySize ? 1 : 2)
                    LazyVGrid(columns: columns, spacing: 8) {
                        ForEach(suggestions, id: \.text) { suggestion in
                            Button {
                                ask(suggestion.text)
                            } label: {
                                VStack(alignment: .leading, spacing: 8) {
                                    Image(systemName: suggestion.symbol)
                                        .font(.system(size: 14, weight: .medium))
                                        .foregroundStyle(Theme.textMuted)
                                    Spacer(minLength: 0)
                                    Text(suggestion.text)
                                        .font(Theme.sans(13.5, relativeTo: .subheadline))
                                        .foregroundStyle(Theme.text)
                                        .multilineTextAlignment(.leading)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                                .frame(maxWidth: .infinity, minHeight: 84, alignment: .topLeading)
                                .padding(12)
                                .background(
                                    Theme.text.opacity(0.045),
                                    in: RoundedRectangle(cornerRadius: 14, style: .continuous)
                                )
                                .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                            }
                            .buttonStyle(PressWashButtonStyle(cornerRadius: 14))
                            .accessibilityIdentifier("workspace-suggestion")
                        }
                    }
                    .padding(.top, 28)
                } else {
                    Text("It can't see any of your sessions yet.")
                        .font(Theme.sans(13, relativeTo: .footnote))
                        .foregroundStyle(Theme.textMuted)
                        .padding(.top, 20)
                    Button("Choose what it can see", action: openSettings)
                        .buttonStyle(.glass)
                        .padding(.top, 12)
                }
            }
            .frame(maxWidth: 520)
            .padding(.horizontal, 20)
            .padding(.vertical, 32)
            .frame(maxWidth: .infinity)
        }
        .scrollBounceBehavior(.basedOnSize)
        // Centred while it fits; from its top when large text overflows.
        .defaultScrollAnchor(.center, for: .alignment)
        .defaultScrollAnchor(.top, for: .initialOffset)
        .accessibilityIdentifier("workspace-start")
    }
}

/// Which empty/loading surface `SessionView` overlays on a transcript.
enum WorkspaceEmptyCanvasKind: Equatable, Sendable {
    case hydrating
    case workspaceStart
    case newTopic
    case none

    static func resolve(
        entries: [MessageEntry],
        pendingSendsEmpty: Bool,
        lastMessageAt: Int64?,
        isLocked: Bool,
        botId: String?,
        chatId: String,
        segments: [BotSegment]
    ) -> WorkspaceEmptyCanvasKind {
        guard !isLocked, pendingSendsEmpty else { return .none }
        if entries.isEmpty, lastMessageAt != nil {
            return .hydrating
        }
        guard lastMessageAt == nil,
            entries.allSatisfy(Topics.isTopicOpeningOnlyEntry),
            let botId
        else { return .none }
        let hasOtherTopic = segments.contains {
            $0.botId == botId && $0.chatId != chatId && $0.id != chatId
        }
        return hasOtherTopic ? .newTopic : .workspaceStart
    }
}

/// Derived metadata for an empty New Topic canvas.
struct NewTopicCanvasInfo: Equatable, Sendable {
    var splitReason: String?
    var previousArchived: BotSegment?
    var archivedCount: Int
    var activeDecisionCount: Int

    static func make(
        botId: String,
        chatId: String,
        segments all: [BotSegment],
        decisions: [TopicDecision],
        entries: [MessageEntry]
    ) -> NewTopicCanvasInfo {
        let mine = Topics.segments(all, of: botId)
        let currentIndex = mine.firstIndex { $0.id == chatId || $0.chatId == chatId }
        let current = currentIndex.map { mine[$0] }
        let opening = Topics.openingPostDetail(entries, chatId: chatId)

        let reasonKind = current?.reason ?? opening?.reason ?? .owner
        let prevId = current?.prev ?? opening?.prevSegmentId
        let prevSegment: BotSegment? =
            if let prevId {
                mine.first { $0.id == prevId }
            } else if let currentIndex, currentIndex > 0 {
                mine[currentIndex - 1]
            } else {
                nil
            }

        let isAutoSplit: Bool =
            switch reasonKind {
            case .idle, .size, .hostTransfer, .migration: true
            case .owner, .first, .unknown: false
            }
        let splitReason: String? =
            if isAutoSplit {
                if let current {
                    topicDividerReason(current, previous: prevSegment)
                } else if let opening {
                    topicDividerReason(
                        BotSegment(
                            id: chatId, botId: botId, chatId: chatId, seq: 0,
                            reason: opening.reason, openedAt: opening.at),
                        previous: prevSegment)
                } else {
                    nil
                }
            } else {
                nil
            }

        let previousArchived: BotSegment? =
            if splitReason != nil, let prevSegment, prevSegment.state != .open {
                prevSegment
            } else {
                nil
            }
        let archivedCount = mine.filter { $0.state != .open }.count
        let activeDecisionCount = Topics.activeDecisions(decisions, of: botId).count

        return NewTopicCanvasInfo(
            splitReason: splitReason,
            previousArchived: previousArchived,
            archivedCount: archivedCount,
            activeDecisionCount: activeDecisionCount)
    }
}

/// Minimal empty canvas for a new topic in an existing workspace:
/// small avatar, "New topic", quiet subtitle (with optional auto-split origin
/// link), and two neutral pills ("What I was handed" inline disclosure +
/// "History").
struct NewTopicCanvasView: View {
    let bot: Bot
    let chatId: String
    let info: NewTopicCanvasInfo
    let loadDigest: (String) async throws -> String?
    let openHistory: () -> Void
    let openPreviousTopic: (BotSegment) -> Void

    @State private var digestExpanded = false
    @State private var digest: Result<String?, Error>?

    var body: some View {
        ScrollView {
            VStack(spacing: 0) {
                BotAvatar(bot: bot, size: 44)
                Text("New topic")
                    .font(Theme.sans(20, weight: .semibold, relativeTo: .title3))
                    .foregroundStyle(Theme.text)
                    .multilineTextAlignment(.center)
                    .padding(.top, 12)
                Text(subtitle)
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                    .multilineTextAlignment(.center)
                    .padding(.top, 4)

                if let previous = info.previousArchived {
                    Button {
                        openPreviousTopic(previous)
                    } label: {
                        HStack(spacing: 4) {
                            Text("From \(previous.cardTitle)")
                                .lineLimit(1)
                                .truncationMode(.tail)
                            Image(systemName: "arrow.up.right")
                                .font(.system(size: 9.5, weight: .medium))
                                .accessibilityHidden(true)
                        }
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textFaint)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .padding(.top, 4)
                    .accessibilityIdentifier("new-topic-prev")
                }

                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 8) {
                        digestPill
                        historyPill
                    }
                    VStack(spacing: 8) {
                        digestPill
                        historyPill
                    }
                }
                .padding(.top, 18)

                if digestExpanded {
                    Text(digestText)
                        .font(Theme.sans(12, relativeTo: .caption))
                        .foregroundStyle(Theme.textMuted)
                        .frame(maxWidth: 520, alignment: .leading)
                        .padding(12)
                        .background(
                            Theme.text.opacity(0.03),
                            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .strokeBorder(Theme.border, lineWidth: 0.5)
                        )
                        .textSelection(.enabled)
                        .padding(.top, 12)
                        .accessibilityIdentifier("new-topic-digest-body")
                }
            }
            .frame(maxWidth: 520)
            .padding(.horizontal, 20)
            .padding(.vertical, 32)
            .frame(maxWidth: .infinity)
        }
        .scrollBounceBehavior(.basedOnSize)
        .defaultScrollAnchor(.center, for: .alignment)
        .defaultScrollAnchor(.top, for: .initialOffset)
        .background(Theme.bg)
        .accessibilityIdentifier("new-topic-canvas")
        .task(id: digestExpanded) {
            guard digestExpanded else { return }
            if case .success = digest { return }
            let targetChatId = chatId
            do {
                let text = try await loadDigest(targetChatId)
                guard !Task.isCancelled, targetChatId == chatId else { return }
                digest = .success(text)
            } catch {
                guard !Task.isCancelled, targetChatId == chatId else { return }
                digest = .failure(error)
            }
        }
    }

    private var subtitle: String {
        if let reason = info.splitReason {
            return "\(bot.name) · \(reason)"
        }
        return bot.name
    }

    private var digestLabel: String {
        if info.activeDecisionCount > 0 {
            return "What I was handed · \(topicDecisionsLabel(info.activeDecisionCount))"
        }
        return "What I was handed"
    }

    private var historyLabel: String {
        info.archivedCount > 0 ? "History · \(info.archivedCount)" : "History"
    }

    private var digestPill: some View {
        Button {
            withAnimation(.easeOut(duration: 0.16)) { digestExpanded.toggle() }
        } label: {
            HStack(spacing: 5) {
                Text(digestLabel)
                    .lineLimit(1)
                Image(systemName: "chevron.down")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.textFaint)
                    .rotationEffect(.degrees(digestExpanded ? 0 : -90))
                    .accessibilityHidden(true)
            }
            .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
            .foregroundStyle(Theme.textMuted)
            .padding(.horizontal, 12)
            .padding(.vertical, 7)
            .background(
                Theme.text.opacity(digestExpanded ? 0.055 : 0.03),
                in: Capsule()
            )
            .overlay(Capsule().strokeBorder(Theme.border, lineWidth: 1))
            .contentShape(Capsule())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 999))
        .accessibilityIdentifier("new-topic-digest-toggle")
    }

    private var historyPill: some View {
        Button(action: openHistory) {
            HStack(spacing: 5) {
                Image(systemName: "clock.arrow.trianglehead.counterclockwise.rotate.90")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.textFaint)
                    .accessibilityHidden(true)
                Text(historyLabel)
                    .lineLimit(1)
            }
            .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
            .foregroundStyle(Theme.textMuted)
            .padding(.horizontal, 12)
            .padding(.vertical, 7)
            .background(Theme.text.opacity(0.03), in: Capsule())
            .overlay(Capsule().strokeBorder(Theme.border, lineWidth: 1))
            .contentShape(Capsule())
        }
        .buttonStyle(PressWashButtonStyle(cornerRadius: 999))
        .accessibilityIdentifier("new-topic-history")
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

/// The banner over a hidden thread: what it belongs to, opening that
/// item's page. The thread itself is read-only.
struct ThreadBanner: View {
    let origin: ThreadOrigin
    let open: (() -> Void)?

    var body: some View {
        Button {
            open?()
        } label: {
            HStack(spacing: 8) {
                Image(systemName: origin.symbol)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.textMuted)
                Text(origin.text)
                    .font(Theme.sans(13, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .truncationMode(.tail)
                if open != nil {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                }
            }
            .padding(.horizontal, 14)
            .frame(minHeight: 36)
            .floatingGlassSurface(in: Capsule(), interactive: open != nil)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .disabled(open == nil)
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .accessibilityHint(open != nil ? "Opens what this session belongs to" : "")
        .accessibilityIdentifier("thread-banner")
    }
}

/// The read-only foot of a hidden thread, where the composer would be.
struct ThreadReadOnlyNote: View {
    var body: some View {
        Label("Only the workspace writes here.", systemImage: "lock")
            .font(Theme.sans(12, relativeTo: .footnote))
            .foregroundStyle(Theme.textFaint)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .accessibilityIdentifier("thread-read-only")
    }
}
