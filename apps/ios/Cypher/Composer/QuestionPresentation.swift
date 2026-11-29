// Display model for QuestionPanel: splits Pi's dialog prompt into header,
// context and selection, and holds the in-progress answer draft.

import Foundation

/// Presentation only: Pi's dialog fallback puts the entire prompt in both
/// header and question. Keep the wire question/options untouched for replies.
struct QuestionPresentation {
    let header: String
    let prompt: String
    let context: String?
    let selection: String?
    let isOptionalComment: Bool
    /// pi-ask-user's RPC multi-select arrives as a free-text prompt listing
    /// numbered options to type back comma-separated. Recovered as real
    /// checkboxes; the answer goes back as that one joined string.
    let listedOptions: [ListedOption]

    struct ListedOption: Equatable {
        let title: String
        let description: String?
    }

    init(_ question: UserInputQuestion) {
        let raw = question.question.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = question.header.trimmingCharacters(in: .whitespacesAndNewlines)
        var body = raw
        var selected: String?
        var listed: [ListedOption] = []
        if question.options.isEmpty, question.multiSelect != true, title != "Optional comment",
            let range = body.range(of: Self.listedOptionsMarker),
            let parsed = Self.parseListedOptions(String(body[range.upperBound...]))
        {
            listed = parsed
            body = String(body[..<range.lowerBound])
        }
        // Only the known comment stage owns this delimiter. Ordinary context
        // may quote these words, and must not be silently reclassified.
        if title == "Optional comment" {
            for marker in ["\n\nSelected option:\n", "\n\nSelected options:\n"] {
                if let range = body.range(of: marker, options: .backwards) {
                    selected = String(body[range.upperBound...])
                    body = String(body[..<range.lowerBound])
                    break
                }
            }
        }
        if let range = body.range(of: "\n\nContext:\n") {
            prompt = String(body[..<range.lowerBound])
            context = String(body[range.upperBound...])
        } else {
            prompt = body
            context = nil
        }
        header =
            title.isEmpty || title == raw || title == prompt || title.contains("\n")
            ? "Your input" : title
        selection = selected
        isOptionalComment = title == "Optional comment" && selected != nil
        listedOptions = listed
    }

    /// `ask_user`'s freeform sentinel (cypher-proto `ASK_USER_FREEFORM_OPTION`):
    /// picking it asks the next stage for typed text.
    static let customAnswerOption = "✏️ Type custom response..."

    /// Whether `label` is the sentinel: exactly it, trimmed, never another
    /// label however it starts (protocol/vectors/ask-user-options-v1.json,
    /// the rule every client and the engine run).
    static func isFreeformOption(_ label: String) -> Bool {
        label.trimmingCharacters(in: .whitespacesAndNewlines) == customAnswerOption
    }
    static let listedOptionsMarker = "\n\nOptions (select one or more):\n"

    /// `1. title — description` rows; lines that don't start the next number
    /// continue the previous description. Anything else isn't the list.
    static func parseListedOptions(_ list: String) -> [ListedOption]? {
        var rows: [(title: String, description: String?)] = []
        for line in list.replacingOccurrences(of: "\r\n", with: "\n").split(
            separator: "\n", omittingEmptySubsequences: false)
        {
            let prefix = "\(rows.count + 1). "
            if line.hasPrefix(prefix) {
                let row = line.dropFirst(prefix.count)
                if let dash = row.range(of: " — ") {
                    rows.append(
                        (
                            String(row[..<dash.lowerBound]).trimmingCharacters(in: .whitespaces),
                            String(row[dash.upperBound...]).trimmingCharacters(in: .whitespaces)
                        ))
                } else {
                    rows.append((row.trimmingCharacters(in: .whitespaces), nil))
                }
            } else if !rows.isEmpty {
                let text = line.trimmingCharacters(in: .whitespaces)
                guard !text.isEmpty else { continue }
                let previous = rows[rows.count - 1].description
                rows[rows.count - 1].description = previous.map { "\($0)\n\(text)" } ?? text
            } else if !line.trimmingCharacters(in: .whitespaces).isEmpty {
                return nil
            }
        }
        guard !rows.isEmpty, !rows.contains(where: { $0.title.isEmpty }) else { return nil }
        return rows.map { ListedOption(title: $0.title, description: $0.description) }
    }

    /// The question as the panel renders it: listed options become a real
    /// multi-select. The wire question is still what answers are keyed on.
    func displayQuestion(_ wire: UserInputQuestion) -> UserInputQuestion {
        guard !listedOptions.isEmpty else { return wire }
        var question = wire
        question.options = listedOptions.map(\.title)
        question.multiSelect = true
        return question
    }
}

/// Answer order follows the original options, not Set iteration. Whitespace
/// alone is not an answer, and choosing an option clears any custom draft.
struct QuestionAnswerDraft {
    var picked: [String: Set<String>] = [:]
    var typed: [String: String] = [:]

    mutating func select(_ option: String, for question: UserInputQuestion) {
        typed[question.id] = nil
        if question.multiSelect == true {
            if picked[question.id, default: []].contains(option) {
                picked[question.id]?.remove(option)
            } else {
                picked[question.id, default: []].insert(option)
            }
        } else {
            picked[question.id] = [option]
        }
    }

    func hasAnswer(for question: UserInputQuestion) -> Bool {
        !text(for: question).isEmpty || !picked[question.id, default: []].isEmpty
    }

    func text(for question: UserInputQuestion) -> String {
        (typed[question.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Answers for the wire questions (not their display forms).
    func answers(for questions: [UserInputQuestion]) -> [UserInputAnswer] {
        questions.map { question in
            let text = text(for: question)
            guard text.isEmpty else { return UserInputAnswer(questionId: question.id, labels: [text]) }
            let presentation = QuestionPresentation(question)
            let picks = presentation.displayQuestion(question).options.filter {
                picked[question.id, default: []].contains($0)
            }
            let labels: [String]
            if !presentation.listedOptions.isEmpty {
                labels = picks.isEmpty ? [] : [picks.joined(separator: ", ")]
            } else if picks.isEmpty && presentation.isOptionalComment {
                // A blank optional comment is an answer, not a dismissal: no
                // labels at all reach pi-ask-user as a cancel, which throws
                // away the option picked in the stage before.
                labels = [""]
            } else {
                labels = picks
            }
            return UserInputAnswer(questionId: question.id, labels: labels)
        }
    }
}

/// A question card's state across its pages: the page it is on, the draft
/// and which pages write their own answer. The composer's QuestionPanel and
/// the Needs you card (`AskingQuestionForm`) both run this one model, so a
/// question answered either way goes back the same (`answers`).
struct QuestionFlow {
    private(set) var page = 0
    var draft = QuestionAnswerDraft()
    /// Pages whose "Write an answer" was chosen: their field shows.
    private(set) var customAnswers: Set<String> = []

    /// One page as a card draws it.
    struct Page {
        /// The question as it came (answers are keyed on it).
        let wire: UserInputQuestion
        let presentation: QuestionPresentation
        /// Its display form: listed options become a real multi-select.
        let question: UserInputQuestion
        let index: Int
        let count: Int

        var isLast: Bool { index >= count - 1 }
    }

    /// What Next/Send did.
    enum Step: Equatable {
        /// Not ready: nothing picked or typed.
        case stay
        /// On to the next page.
        case next
        /// Every page is answered: send these.
        case send([UserInputAnswer])
    }

    func current(_ questions: [UserInputQuestion]) -> Page? {
        guard !questions.isEmpty else { return nil }
        let index = min(max(page, 0), questions.count - 1)
        let wire = questions[index]
        let presentation = QuestionPresentation(wire)
        return Page(
            wire: wire, presentation: presentation, question: presentation.displayQuestion(wire), index: index,
            count: questions.count)
    }

    func answered(_ page: Page) -> Bool { draft.hasAnswer(for: page.question) }

    /// A blank optional comment may go on (it sends the pick as is).
    func canContinue(_ page: Page) -> Bool { answered(page) || page.presentation.isOptionalComment }

    func primaryTitle(_ page: Page) -> String {
        if !page.isLast { return "Next" }
        return page.presentation.isOptionalComment && !answered(page) ? "Skip" : "Send answer"
    }

    /// The page takes typed text: it has no options, or its own answer was
    /// asked for.
    func showsField(_ page: Page) -> Bool {
        page.question.options.isEmpty || customAnswers.contains(page.question.id)
    }

    /// A way to write an answer beside the options. The dialog's own
    /// custom-response sentinel is already one, so it gets no second.
    func offersWriteAnswer(_ page: Page) -> Bool {
        !showsField(page) && !page.question.options.contains(where: QuestionPresentation.isFreeformOption)
    }

    func isPicked(_ option: String, on page: Page) -> Bool {
        draft.picked[page.question.id, default: []].contains(option)
    }

    mutating func select(_ option: String, on page: Page) {
        customAnswers.remove(page.question.id)
        draft.select(option, for: page.question)
    }

    mutating func writeAnswer(on page: Page) {
        draft.picked[page.question.id] = []
        customAnswers.insert(page.question.id)
    }

    mutating func back() {
        if page > 0 { page -= 1 }
    }

    /// Next or Send on the current page.
    mutating func advance(_ questions: [UserInputQuestion]) -> Step {
        guard let current = current(questions), canContinue(current) else { return .stay }
        if !current.isLast {
            page = current.index + 1
            return .next
        }
        return .send(draft.answers(for: questions))
    }
}
