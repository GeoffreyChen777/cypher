// A session's question answered in its Needs you card, whatever it takes
// (needs/question.rs): one pick, several, a typed answer, pi-ask-user's
// optional comment after a pick, and a batch stepped through one page at a
// time. The card runs the composer's own question model (QuestionFlow: the
// same pages, picks, written answers and comment rules, the same answers)
// and answers through the same `SessionStore.respondInput`, so a question
// answered here reaches the session exactly as one answered in its chat.

import SwiftUI

/// What a question card draws for the page it is on: pure, so every kind of
/// question is pinned by a test without a view.
struct AskingCardShape: Equatable {
    struct Option: Equatable {
        /// The wire label (what an answer carries).
        let label: String
        /// What the button says: the custom-response sentinel reads as the
        /// composer's "Write a custom answer".
        let title: String
        let picked: Bool
        let custom: Bool
    }

    let title: String
    let context: String?
    /// "1 of 3" on a batch.
    let step: String?
    /// What the optional comment is about: the pick(s) already sent.
    let picks: String?
    let options: [Option]
    let multi: Bool
    /// The field's placeholder, when the page takes typed text.
    let field: String?
    /// "Write an answer" beside the options.
    let writeAnswer: Bool
    let back: Bool
    /// Next or Send, and whether it may go on; nil when a tap answers.
    let primary: String?
    let canContinue: Bool

    /// The card for `flow`'s page of `questions`.
    init?(flow: QuestionFlow, questions: [UserInputQuestion]) {
        guard let page = flow.current(questions) else { return nil }
        let shown = page.presentation
        let prompt = shown.prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        title = prompt.isEmpty ? page.wire.header : prompt
        context = shown.context?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty
        step = page.count > 1 ? "\(page.index + 1) of \(page.count)" : nil
        picks = shown.selection.map(Self.picksLine)
        let typed = flow.draft.text(for: page.question)
        options = page.question.options.map { label in
            let custom = label == QuestionPresentation.customAnswerOption
            return Option(
                label: label, title: custom ? "Write a custom answer" : label,
                picked: flow.isPicked(label, on: page) && typed.isEmpty, custom: custom)
        }
        multi = page.question.multiSelect == true
        let field = flow.showsField(page)
        self.field = field ? (shown.isOptionalComment ? "Add a comment (optional)" : "Your answer") : nil
        writeAnswer = flow.offersWriteAnswer(page)
        back = page.index > 0
        // One question answered by one pick: a tap sends it.
        let oneTap = page.count == 1 && !multi && !field && !page.question.options.isEmpty
        primary = oneTap ? nil : flow.primaryTitle(page)
        canContinue = flow.canContinue(page)
    }

    /// "- Blue\n- Red" (the comment stage's selection) as "Blue, Red".
    static func picksLine(_ selection: String) -> String {
        selection.split(separator: "\n")
            .map { line in
                let text = line.trimmingCharacters(in: .whitespaces)
                return text.hasPrefix("- ") ? String(text.dropFirst(2)) : text
            }
            .filter { !$0.isEmpty }
            .joined(separator: ", ")
    }
}

extension String {
    fileprivate var nilIfEmpty: String? { isEmpty ? nil : self }
}

/// The card of a session's open question that isn't a permission prompt
/// (needs.rs `question_content`): its page's headline as the title, its
/// context, the pick a comment is about, the answers as buttons of the one
/// decision height, the field, and Back / Next / Send. Made per request
/// (`.id`), so another stage or an answer from elsewhere starts afresh.
struct AskingQuestionForm: View {
    let request: AskingCard.Request
    let source: String
    var at: Int64?
    var titleLines: Int?
    var link: NeedsCardLink?
    var linkId: String?
    var canAnswer: Bool
    let respond: (String, [UserInputAnswer]) -> Void

    @State private var flow = QuestionFlow()
    @FocusState private var fieldFocused: Bool

    var body: some View {
        if let shape = AskingCardShape(flow: flow, questions: request.questions),
            let page = flow.current(request.questions)
        {
            NeedsYouCard(
                symbol: "questionmark.circle", source: source, at: at, title: shape.title, titleLines: titleLines,
                link: link, linkId: linkId
            ) {
                VStack(alignment: .leading, spacing: 8) {
                    if let step = shape.step {
                        Text(step)
                            .font(Theme.sans(13, relativeTo: .footnote))
                            .foregroundStyle(Theme.textFaint)
                            .monospacedDigit()
                            .accessibilityIdentifier("asking-step")
                    }
                    if let context = shape.context { NeedsCardCopy(text: context) }
                    if let picks = shape.picks {
                        NeedsCardNote(text: "Your pick: \(picks)")
                            .accessibilityIdentifier("asking-picks")
                    }
                }
            } actions: {
                VStack(alignment: .leading, spacing: NeedsCardMetrics.buttonGap) {
                    if shape.primary == nil {
                        // One pick answers: each answer is a button.
                        NeedsCardButtonRow {
                            ForEach(Array(shape.options.enumerated()), id: \.offset) { ix, option in
                                NeedsCardButton(title: option.title, identifier: "asking-option-\(ix)") {
                                    respond(
                                        request.requestId,
                                        [UserInputAnswer(questionId: page.wire.id, labels: [option.label])])
                                }
                            }
                        }
                    } else {
                        ForEach(Array(shape.options.enumerated()), id: \.offset) { ix, option in
                            NeedsCardChoice(option: option, multi: shape.multi) {
                                fieldFocused = false
                                flow.select(option.label, on: page)
                            }
                            .accessibilityIdentifier("asking-option-\(ix)")
                        }
                        if shape.writeAnswer {
                            NeedsCardChoice(
                                option: .init(label: "", title: "Write an answer", picked: false, custom: true),
                                multi: false
                            ) {
                                flow.writeAnswer(on: page)
                                fieldFocused = true
                            }
                            .accessibilityIdentifier("asking-write")
                        }
                        if let placeholder = shape.field {
                            TextField(
                                placeholder,
                                text: Binding(
                                    get: { flow.draft.typed[page.question.id] ?? "" },
                                    set: { flow.draft.typed[page.question.id] = $0 }),
                                axis: .vertical
                            )
                            .font(Theme.sans(15, relativeTo: .subheadline))
                            .foregroundStyle(Theme.text)
                            .lineLimit(1...5)
                            .padding(.horizontal, 14)
                            .frame(minHeight: Theme.decisionHeight)
                            .background(
                                Theme.groupedInset, in: .rect(cornerRadius: Theme.cardInsetRadius, style: .continuous)
                            )
                            .focused($fieldFocused)
                            .accessibilityIdentifier("asking-field")
                        }
                        footer(shape)
                    }
                }
                .disabled(!canAnswer)
            }
        }
    }

    private func footer(_ shape: AskingCardShape) -> some View {
        NeedsCardButtonRow {
            if shape.back {
                NeedsCardButton(title: "Back", identifier: "asking-back") {
                    fieldFocused = false
                    flow.back()
                }
            }
            submit(shape)
        } stacked: {
            submit(shape)
            if shape.back {
                NeedsCardButton(title: "Back", identifier: "asking-back") {
                    fieldFocused = false
                    flow.back()
                }
            }
        }
    }

    private func submit(_ shape: AskingCardShape) -> some View {
        NeedsCardButton(title: shape.primary ?? "Send answer", kind: .primary, identifier: "asking-submit") {
            fieldFocused = false
            if case .send(let answers) = flow.advance(request.questions) {
                respond(request.requestId, answers)
            }
        }
        .disabled(!shape.canContinue)
    }
}

/// One answer to pick on a card that takes more than a tap: a glass capsule
/// of the decision buttons' one height, a checkbox or a radio before its
/// title in the app's ink, filled once picked.
struct NeedsCardChoice: View {
    let option: AskingCardShape.Option
    let multi: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: symbol)
                    .font(Theme.sans(15, weight: .regular, relativeTo: .subheadline))
                    .foregroundStyle(option.picked ? Theme.text : Theme.textFaint)
                    .accessibilityHidden(true)
                Text(option.title)
                    .font(Theme.sans(15, weight: option.picked ? .semibold : .regular, relativeTo: .subheadline))
                    .foregroundStyle(option.custom ? Theme.textMuted : Theme.text)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 4)
            .decisionControl(.capsule)
        }
        .decisionButtonStyle(.capsule, prominent: false)
        .accessibilityAddTraits(option.picked ? [.isSelected] : [])
    }

    private var symbol: String {
        if option.custom { return "square.and.pencil" }
        if multi { return option.picked ? "checkmark.square.fill" : "square" }
        return option.picked ? "checkmark.circle.fill" : "circle"
    }
}
