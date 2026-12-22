// What needs the owner (needs.rs), in one place: the Needs you page stacks
// a card per item (NeedsYouCard.swift), most pressing first, each with its
// decision in it: an action or a plan to approve, a permission prompt or a
// question from a session the workspace runs (a plan's worker, a routine),
// answered where it stands. A card's head still opens the item's own page
// for its context (the plan's steps, the session, the drafted answer to
// review), which leads with the same card.

import SwiftUI

/// One Needs you row in a list: it opens its page (the workspace's own
/// question opens its chat), and approvals and plans decide in place —
/// Decline and Approve as round glass icon buttons at the row's end (under
/// it at an accessibility text size), and again on a swipe or a long press.
struct NeedsYouRowLink: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openBotChat) private var openChat
    @Environment(\.dynamicTypeSize) private var typeSize
    let row: BoardNeedRow
    let actions: BotActionRunner

    var body: some View {
        Group {
            if let page = BotPage.settling(row.item) {
                NavigationLink(value: page) { label }
            } else {
                Button {
                    if case .chat(let chatId) = row.item { openChat?(chatId) }
                } label: {
                    label
                }
                .tint(Theme.text)
            }
        }
        .accessibilityIdentifier("need-\(row.id)")
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            ForEach(decisions, id: \.title) { decision in
                Button(decision.title, systemImage: decision.symbol, role: decision.role) {
                    actions.run(decision.perform)
                }
                .tint(decision.role == .destructive ? Theme.danger : Theme.success)
            }
        }
        .contextMenu {
            ForEach(decisions.reversed(), id: \.title) { decision in
                Button(decision.title, systemImage: decision.symbol, role: decision.role) {
                    actions.run(decision.perform)
                }
            }
        }
    }

    /// The row, and its decisions after it. The buttons carry their own
    /// style, so the list takes a tap on one for the button's alone, not
    /// the row's.
    @ViewBuilder
    private var label: some View {
        let decisions = decisions
        if decisions.isEmpty {
            NeedRowView(row: row)
        } else {
            let layout =
                typeSize.isAccessibilitySize
                ? AnyLayout(VStackLayout(alignment: .leading, spacing: Theme.iconButtonGap))
                : AnyLayout(HStackLayout(alignment: .center, spacing: Theme.iconButtonGap))
            layout {
                NeedRowView(row: row, titleLines: 2, timeInSub: !typeSize.isAccessibilitySize)
                HStack(spacing: Theme.iconButtonGap) {
                    // Decline first, Approve at the end: the order of the
                    // card's buttons.
                    ForEach(decisions.reversed(), id: \.title) { decision in
                        GlassIconButton(
                            symbol: decision.symbol, label: decision.title,
                            tone: decision.role == .destructive ? .destructive : .prominent
                        ) {
                            actions.run(decision.perform)
                        }
                        .accessibilityIdentifier(
                            "row-\(decision.role == .destructive ? "decline" : "approve")-\(row.id)")
                    }
                }
                .disabled(actions.busy)
                // Under the row's text, in line with its title.
                .padding(.leading, typeSize.isAccessibilitySize ? BoardRowMetrics.textInset : 0)
            }
        }
    }

    private struct Decision {
        let title: String
        let symbol: String
        var role: ButtonRole?
        let perform: @MainActor () async throws -> Void
    }

    /// The decisions one tap settles: an approval's and a plan's.
    private var decisions: [Decision] {
        switch row.item {
        case .approval(let id):
            return [
                Decision(title: "Approve", symbol: "checkmark") {
                    try await model.workspaceData().resolveApproval(approvalId: id, approve: true)
                },
                Decision(title: "Decline", symbol: "xmark", role: .destructive) {
                    try await model.workspaceData().resolveApproval(approvalId: id, approve: false)
                },
            ]
        case .plan(let id):
            return [
                Decision(title: "Approve", symbol: "checkmark") {
                    try await model.workspaceData().resolvePlan(workId: id, approve: true)
                },
                Decision(title: "Reject", symbol: "xmark", role: .destructive) {
                    try await model.workspaceData().resolvePlan(workId: id, approve: false)
                },
            ]
        default:
            return []
        }
    }
}

/// The page: a card per item, most pressing first, each answered in place
/// (needs.rs `render_needs_page`). A card's head opens the item's page.
struct NeedsYouPage: View {
    @Environment(AppModel.self) private var model
    let botId: String
    @State private var actions = BotActionRunner()
    @State private var followUp = NeedsFollowUp()

    var body: some View {
        let rows = model.bot(id: botId).flatMap { bot in model.data?.boardNeedRows(bot) } ?? []
        BotCardPage(
            title: "Needs you",
            symbol: "exclamationmark.circle",
            tint: rows.isEmpty ? Theme.textMuted : Theme.warning,
            accentGlyphBackground: !rows.isEmpty,
            badgeCount: rows.count
        ) {
            ForEach(rows) { row in
                NeedsYouItemCard(row: row, actions: actions)
            }
        }
        .overlay {
            // An answered question's next stage is on its way: no "Nothing
            // needs you" in between (NeedsFollowUp).
            if rows.isEmpty, !followUp.holds(now: Date()) {
                BotEmptyState(
                    symbol: "checkmark.circle", title: "Nothing needs you",
                    hint: "Approvals, permission prompts, questions and answers to review land here.")
            }
        }
        .environment(\.needsQuestionAnswered, { followUp.answered() })
        .onChange(of: rows.isEmpty, initial: true) { _, empty in
            guard followUp.pageChanged(empty: empty, now: Date()) else { return }
            Task { @MainActor in
                try? await Task.sleep(for: .seconds(NeedsFollowUp.grace))
                followUp.graceOver(now: Date())
            }
        }
        .botActionAlert(actions)
    }
}

extension EnvironmentValues {
    /// Tells the Needs you page that one of its cards answered a question
    /// (NeedsFollowUp). nil off that page.
    @Entry var needsQuestionAnswered: (() -> Void)? = nil
}

/// An answered question's grace on the Needs you page (needs.rs
/// `FOLLOW_UP_GRACE`, `close_needs_when_done`): a question's next stage (a
/// batch's next page, the comment after a pick, the answer after "Write a
/// different answer…") is a new request its session opens only once the
/// answer lands, so for a moment the page is empty although more is on its
/// way. While the grace holds the page stays as it is, and the next stage
/// takes the answered one's place; after it, an empty page says so.
struct NeedsFollowUp: Equatable {
    /// needs.rs `FOLLOW_UP_GRACE`.
    static let grace: TimeInterval = 2
    /// A card answered a question and its grace isn't over.
    private(set) var pending = false
    /// Since when the page has been empty after the answer.
    private(set) var emptySince: Date?

    /// A card on the page answered a question.
    mutating func answered() {
        pending = true
        emptySince = nil
    }

    /// The page became empty (or not) at `now`; true when that starts a
    /// grace (the caller looks again once it is over).
    mutating func pageChanged(empty: Bool, now: Date) -> Bool {
        guard pending else { return false }
        guard empty else {
            emptySince = nil
            return false
        }
        if emptySince != nil { return false }
        emptySince = now
        return true
    }

    /// Whether the grace still keeps an empty page from saying so.
    func holds(now: Date) -> Bool {
        guard pending else { return false }
        guard let emptySince else { return true }
        return now.timeIntervalSince(emptySince) < Self.grace
    }

    /// The grace started at `emptySince` may be over at `now`.
    mutating func graceOver(now: Date) {
        if let emptySince, now.timeIntervalSince(emptySince) >= Self.grace { pending = false }
    }
}

/// One item's card on the Needs you page, with its decision (needs.rs
/// `need_content`): an approval's or a plan's buttons, a session's question
/// answered here, the way into the chat or to the answer to review.
struct NeedsYouItemCard: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openBotChat) private var openChat
    let row: BoardNeedRow
    let actions: BotActionRunner

    var body: some View {
        switch row.item {
        case .approval(let id):
            card {
                if let reason = model.data?.approval(id: id)?.reason, !reason.isEmpty {
                    NeedsCardCopy(text: reason)
                }
            } actions: {
                NeedsCardDecisions(
                    refusals: [
                        BotDecision(title: "Decline", role: .destructive) {
                            actions.run {
                                try await model.workspaceData().resolveApproval(approvalId: id, approve: false)
                            }
                        }
                    ],
                    approvals: [
                        BotDecision(title: "Approve", role: .primary) {
                            actions.run {
                                try await model.workspaceData().resolveApproval(approvalId: id, approve: true)
                            }
                        }
                    ], busy: actions.busy)
            }
        case .plan(let id):
            card {
                if let summary = model.data?.work(id: id)?.summary.map(singleLine), !summary.isEmpty {
                    NeedsCardCopy(text: summary, lines: 3)
                }
            } actions: {
                NeedsCardDecisions(
                    refusals: [
                        BotDecision(title: "Reject", role: .destructive) {
                            actions.run { try await model.workspaceData().resolvePlan(workId: id, approve: false) }
                        }
                    ],
                    approvals: [
                        BotDecision(title: "Approve", role: .primary) {
                            actions.run { try await model.workspaceData().resolvePlan(workId: id, approve: true) }
                        }
                    ], busy: actions.busy)
            }
        case .asking(let chatId, _):
            // Answered where it is open: the session, or the subagent's
            // child chat under it that asks.
            if let chat = model.chat(id: row.askingChatId ?? chatId), let store = model.sessionStore(for: chat) {
                AskingCard(
                    chat: chat, store: store, source: row.source, at: row.at, link: link, linkId: linkId,
                    waiting: row.waiting)
            } else {
                card { NeedsCardNote(text: "The session syncs from the device it runs on.") }
            }
        case .chat(let chatId):
            card {
                if !row.sub.isEmpty { NeedsCardCopy(text: row.sub, lines: 3) }
            } actions: {
                NeedsCardButton(title: "Answer in the chat") { openChat?(chatId) }
            }
        case .review(let id):
            card {
                EmptyView()
            } actions: {
                NeedsCardLinkButton(title: "Review the answer", page: .exchange(id))
            }
        }
    }

    private var link: NeedsCardLink? {
        if let page = BotPage.settling(row.item) { return .page(page) }
        if case .chat(let chatId) = row.item { return .perform { openChat?(chatId) } }
        return nil
    }

    private var linkId: String { "need-\(row.id)" }

    private func card<Content: View, Actions: View>(
        @ViewBuilder content: () -> Content, @ViewBuilder actions: () -> Actions
    ) -> some View {
        NeedsYouCard(
            symbol: row.symbol, tint: row.tone == nil ? Theme.warning : Theme.textMuted, lineIcon: row.tone?.icon,
            source: row.source, at: row.at, title: row.title, link: link, linkId: linkId,
            content: content, actions: actions)
    }

    private func card<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        card(content: content, actions: { EmptyView() })
    }
}

// MARK: - A session's question, answered in place

/// The open question of a session the workspace runs, as its card, answered
/// where it stands (needs.rs `asking_content`): a permission prompt titled
/// by its card's consequence (else its question), with what it asks about
/// and the extension's own options; any other question in AskingQuestionForm, whatever it takes.
struct AskingCard: View {
    typealias Request = (entryId: String, requestId: String, questions: [UserInputQuestion])

    @Environment(AppModel.self) private var model
    @Environment(\.openBotChat) private var openChat
    let chat: Chat
    let store: SessionStore
    let source: String
    var at: Int64?
    var link: NeedsCardLink?
    var linkId: String?
    /// On the session's own page: the title in full, and no way into the
    /// session (the page's bar has it).
    var onPage = false
    /// Its question waits for its device, which is offline.
    var waiting = false
    @Environment(\.needsQuestionAnswered) private var questionAnswered
    @State private var answerError: String?

    var body: some View {
        // One this device answered is gone from here: the card says what came
        // of the answer instead (`status`).
        let request = store.openInputRequest
        Group {
            if request == nil, let ask = model.sessionRow(chatId: chat.id)?.asking, let goal = ask.goal {
                // Its blocked goal waits on the owner (§14.5).
                GoalNeedsCard(
                    chat: chat, requestId: ask.requestId, ask: goal, source: source, at: at,
                    titleLines: titleLines, link: link, linkId: linkId, canAnswer: canAnswer
                )
                .id(ask.requestId)
            } else if let request, let question = request.questions.first {
                if request.questions.count == 1, let permission = PermissionRequest(question) {
                    // Titled by the card's consequence; by the question
                    // from a Runtime before the card.
                    card(title: Self.permissionTitle(question, permission), tone: Self.permissionTone(question)) {
                        PermissionPanel(
                            requestId: request.requestId, question: question, request: permission,
                            canRespond: canAnswer, style: .embedded
                        ) { requestId, answers in
                            respond(requestId, answers)
                        }
                    }
                } else {
                    questionCard(request)
                }
            } else {
                card(title: singleLine(chat.displayTitle)) {
                    NeedsCardNote(text: status)
                }
            }
        }
        .alert(
            "Couldn't answer",
            isPresented: Binding(get: { answerError != nil }, set: { if !$0 { answerError = nil } })
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(answerError ?? "")
        }
    }

    /// Any other question, answered here whatever it takes
    /// (AskingQuestionForm): one pick, several, a typed answer, a comment,
    /// a batch. Made again for each request.
    private func questionCard(_ request: Request) -> some View {
        AskingQuestionForm(
            request: request, source: source, at: at, titleLines: titleLines, link: link, linkId: linkId,
            canAnswer: canAnswer
        ) { requestId, answers in
            respond(requestId, answers)
        }
        .id(request.requestId)
    }

    private var titleLines: Int? { onPage ? nil : 3 }

    /// A permission prompt's title: its card's consequence (design §6.1),
    /// else the question's own line. Pure.
    static func permissionTitle(_ question: UserInputQuestion, _ request: PermissionRequest) -> String {
        question.permission?.card.map { PermissionCardModel($0).plainTitle } ?? request.question
    }

    /// What the card says with no question open: first what came of the
    /// answer sent from this device (CommandOutcome.answer: "Sending…", or
    /// the host's reason for turning it down).
    private var status: String {
        Self.status(
            sent: store.sentAnswerOutcome, waiting: waiting, loaded: !store.entries.isEmpty,
            asking: model.data?.sessionAsking(chat.id) ?? (model.indicator(for: chat) == .awaitingInput))
    }

    /// The line with no question open: what came of the answer sent from
    /// here, else why there is nothing to answer. Pure.
    static func status(sent: AnswerOutcome?, waiting: Bool, loaded: Bool, asking: Bool) -> String {
        if let line = sent?.text { return line }
        if waiting { return "\(BoardNeedRow.waitingForDevice)." }
        if loaded || !asking { return "Nothing to answer right now." }
        return "Loading the question…"
    }

    /// A permission prompt's glyph: its card header's icon by the shared tone
    /// rule, neutral without a card. Pure.
    static func permissionTone(_ question: UserInputQuestion) -> PermissionCardModel.Tone {
        question.permission?.card.map { PermissionCardModel.Tone($0) } ?? .neutral
    }

    /// The card; a permission prompt's (`tone`) carries its header's icon in
    /// neutral ink instead of the board's amber question mark.
    private func card<Content: View>(
        title: String, tone: PermissionCardModel.Tone? = nil, @ViewBuilder content: () -> Content
    ) -> some View {
        NeedsYouCard(
            symbol: "questionmark.circle", tint: tone == nil ? Theme.warning : Theme.textMuted, lineIcon: tone?.icon,
            source: source, at: at, title: title, titleLines: titleLines, link: link,
            linkId: linkId, content: content)
    }

    private func respond(_ requestId: String, _ answers: [UserInputAnswer]) {
        if store.respondInput(requestId: requestId, answers: answers) {
            questionAnswered?()
        } else {
            answerError = "Couldn't queue your answer. Please retry."
        }
    }

    private var canAnswer: Bool {
        chat.isControllable && (model.demo != nil || (model.connected && model.deviceOnline(chat.deviceId)))
    }
}

// MARK: - Approval

/// An action a background session waits on, as its card: what it is, why
/// it needs you and its state; where it comes from under it; Decline /
/// Approve at the foot.
struct ApprovalPage: View {
    @Environment(AppModel.self) private var model
    let botId: String
    let approvalId: String
    @State private var actions = BotActionRunner()

    var body: some View {
        if let approval = model.data?.approval(id: approvalId) {
            page(approval)
        } else {
            BotEmptyState(
                symbol: "checkmark.shield", title: "Approval gone",
                hint: "It was decided or removed on another device."
            )
            .rightPanelFallbackChrome(title: "Approval", symbol: "checkmark.shield")
        }
    }

    private func page(_ approval: BotApproval) -> some View {
        let work = approval.workId.flatMap { model.data?.work(id: $0) }
        let thread = model.chat(id: approval.threadChatId)
        return BotCardPage(
            title: "Approval",
            symbol: "checkmark.shield",
            tint: approval.awaiting ? Theme.warning : Theme.textMuted,
            accentGlyphBackground: approval.awaiting
        ) {
            NeedsYouCard(
                symbol: "checkmark.shield", tint: approval.awaiting ? Theme.warning : Theme.textMuted,
                // Where it comes from is the From card's: the head says what it is.
                source: "Action to approve", at: approval.createdAt, title: singleLine(approval.action), titleLines: nil
            ) {
                VStack(alignment: .leading, spacing: 10) {
                    if !approval.reason.isEmpty { NeedsCardCopy(text: approval.reason, lines: nil) }
                    BotStatusText(approval.status, size: 14)
                        .accessibilityElement(children: .combine)
                        .accessibilityIdentifier("approval-status")
                }
            }
            if work != nil || thread != nil {
                BotCardSection(title: "From") {
                    VStack(alignment: .leading, spacing: 0) {
                        if let work {
                            NavigationLink(value: BotPage.workItem(work.id)) {
                                BoardRow(title: singleLine(work.title), sub: work.phaseLine()) { WorkMark(work: work) }
                                    .cardLinkRow()
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("approval-work")
                        }
                        if work != nil, thread != nil { CardDivider() }
                        if thread != nil {
                            NavigationLink(value: BotThreadLink(chatId: approval.threadChatId)) {
                                BoardRow(title: "Open session", sub: "Where it asked, read-only") {
                                    BoardGlyph(symbol: "bubble.left.and.text.bubble.right")
                                }
                                .cardLinkRow()
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("approval-thread")
                        }
                    }
                    .needsCard(padding: 0)
                }
            }
        }
        .safeAreaInset(edge: .bottom) {
            if approval.awaiting {
                BotDecisionBar(
                    decisions: [
                        BotDecision(title: "Decline", role: .destructive) {
                            actions.run {
                                try await model.workspaceData().resolveApproval(approvalId: approval.id, approve: false)
                            }
                        },
                        BotDecision(title: "Approve", role: .primary) {
                            actions.run {
                                try await model.workspaceData().resolveApproval(approvalId: approval.id, approve: true)
                            }
                        },
                    ], busy: actions.busy)
            }
        }
        .botActionAlert(actions)
    }
}

/// A hairline between the rows of a card.
struct CardDivider: View {
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        Rectangle().fill(Theme.border).frame(height: 1 / displayScale).padding(.leading, NeedsCardMetrics.pad)
    }
}

extension View {
    /// A row of a card that opens something: its padding and a chevron.
    func cardLinkRow() -> some View {
        HStack(spacing: 8) {
            self
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(Theme.textFaint)
                .accessibilityHidden(true)
        }
        .padding(.horizontal, NeedsCardMetrics.pad)
        .padding(.vertical, 10)
        .contentShape(Rectangle())
    }
}

// MARK: - Asking

/// A session the workspace runs, asking: its question as its card (a
/// permission prompt or a single question with options answers here),
/// where it runs and for which work, its latest messages, and the way into
/// the session.
struct AskingPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openBotChat) private var openChat
    let botId: String
    let chatId: String
    let workId: String?

    var body: some View {
        if let chat = model.chat(id: chatId) {
            // The question is answered where it is open: the session or a
            // subagent's child chat under it (plan_asks.rs `PlanQuestion`).
            let question = model.data?.planQuestion(chatId)
            let asker = question.flatMap { model.chat(id: $0.chatId) } ?? chat
            page(chat, asker: asker, waiting: question?.offline == true, store: model.sessionStore(for: asker))
        } else {
            BotEmptyState(
                symbol: "questionmark.circle", title: "Not on this device yet",
                hint: "The session syncs from the device it runs on."
            )
            .rightPanelFallbackChrome(title: "Asking", symbol: "questionmark.circle")
        }
    }

    private func page(_ chat: Chat, asker: Chat, waiting: Bool, store: SessionStore?) -> some View {
        let space = chat.spaceId.flatMap { id in model.spaces.first { $0.id == id } }
        let work = workId.flatMap { model.data?.work(id: $0) }
        // The work and the project are the facts card's: the head names the
        // session.
        let source = singleLine(chat.displayTitle)
        return BotCardPage(
            title: "Asking",
            symbol: "questionmark.circle",
            tint: Theme.warning,
            accentGlyphBackground: true
        ) {
            if let store {
                AskingCard(
                    chat: asker, store: store, source: source, at: chat.lastMessageAt, onPage: true,
                    waiting: waiting)
            } else {
                NeedsYouCard(
                    symbol: "questionmark.circle", source: source, title: singleLine(chat.displayTitle),
                    titleLines: nil
                ) {
                    NeedsCardNote(text: "Loading the session…")
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                if let space {
                    BotFact(label: "Project", value: "\(space.displayName) · \(model.deviceName(space.deviceId))")
                        .padding(.horizontal, NeedsCardMetrics.pad)
                        .padding(.vertical, 11)
                    CardDivider()
                }
                if let work {
                    NavigationLink(value: BotPage.workItem(work.id)) {
                        BotFact(label: "From", value: singleLine(work.title)).cardLinkRow()
                    }
                    .buttonStyle(.plain)
                } else {
                    BotFact(label: "From", value: model.bot(id: botId)?.name ?? "The workspace")
                        .padding(.horizontal, NeedsCardMetrics.pad)
                        .padding(.vertical, 11)
                }
                if waiting {
                    CardDivider()
                    BotFact(status: BotStatusLabel(BoardNeedRow.waitingForDevice, .waiting, symbol: "wifi.slash"))
                        .padding(.horizontal, NeedsCardMetrics.pad)
                        .padding(.vertical, 11)
                        .accessibilityIdentifier("asking-waiting")
                }
            }
            .needsCard(padding: 0)
            if let store {
                let recent = recentMessages(store.entries)
                if !recent.isEmpty {
                    BotCardSection(title: "Latest in the session") {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(recent.enumerated()), id: \.offset) { ix, message in
                                if ix > 0 { CardDivider() }
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(
                                        message.fromWorkspace ? (model.bot(id: botId)?.name ?? "Workspace") : "Session"
                                    )
                                    .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                                    .foregroundStyle(Theme.textMuted)
                                    Text(message.text)
                                        .font(Theme.sans(14, relativeTo: .body))
                                        .foregroundStyle(Theme.text)
                                        .lineLimit(6)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, NeedsCardMetrics.pad)
                                .padding(.vertical, 11)
                            }
                        }
                        .needsCard(padding: 0)
                    }
                }
            }
        }
        .safeAreaInset(edge: .bottom) {
            BotDecisionBar(
                decisions: [BotDecision(title: "Open session", role: .primary) { openChat?(chatId) }])
        }
    }
}

/// The last `count` messages of a session with text, oldest first, as (sent
/// by the workspace, text): one plain paragraph each, clipped (needs.rs
/// `recent_messages`).
func recentMessages(_ entries: [MessageEntry], count: Int = 3) -> [(fromWorkspace: Bool, text: String)] {
    var out: [(fromWorkspace: Bool, text: String)] = []
    for entry in entries.reversed() where out.count < count {
        let fromWorkspace: Bool
        switch entry.role {
        case .user: fromWorkspace = true
        case .assistant: fromWorkspace = false
        default: continue
        }
        let text = entry.parts.compactMap { part -> String? in
            if case .text(_, let text, _) = part { return text }
            return nil
        }.joined(separator: " ")
        let plain = singleLine(plainMarkdown(text))
        if !plain.isEmpty { out.append((fromWorkspace, clip(plain, max: 280))) }
    }
    return out.reversed()
}
