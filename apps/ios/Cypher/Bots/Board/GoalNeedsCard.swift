// A session's blocked goal as its Needs you card (docs/design/commands.md
// §14.5; the desktop twin is crates/ui/src/shell/bots/needs/goal.rs): the
// goal waits on the owner like a question (its session row's `asking` names
// it), and the card settles it with the goal strip's own actions
// (GoalStrip, protocol/vectors/goal-strip-v1.json): Resume — with the
// owner's answer when one is typed —, Edit and Clear, sent to the session's
// host as `SetChatGoal`.

import SwiftUI

/// What the card draws for a blocked goal: pure, so tests pin it without a
/// view.
struct GoalNeedsShape: Equatable {
    enum Choice: String, Equatable {
        case resume, answer, edit, clear, save, cancel
    }

    var title: String
    /// The blocker, as the strip's detail reads it.
    var detail: String?
    var field: String
    /// Left to right; the last is the primary.
    var buttons: [(button: Choice, title: String)]
    /// Whether the primary may go.
    var canContinue: Bool

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.title == rhs.title && lhs.detail == rhs.detail && lhs.field == rhs.field
            && lhs.buttons.map(\.button) == rhs.buttons.map(\.button)
            && lhs.buttons.map(\.title) == rhs.buttons.map(\.title) && lhs.canContinue == rhs.canContinue
    }

    /// The card for `ask` with `typed` in its field (`editing`: the field
    /// holds the objective). The actions are the strip's for a blocked goal.
    init(ask: GoalAsk, editing: Bool, typed: String) {
        var goal: [String: Any] = ["objective": ask.objective, "status": "blocked"]
        if let reason = ask.reason { goal["stoppedReason"] = reason }
        let strip = GoalStrip.from(frame: ["goal": goal])
        title = strip?.objective ?? ask.objective
        detail = strip?.detail
        let text = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        if editing {
            field = "The goal"
            buttons = [(.cancel, "Cancel"), (.save, "Save goal")]
            canContinue = !text.isEmpty && text != ask.objective.trimmingCharacters(in: .whitespacesAndNewlines)
            return
        }
        field = "Answer, then resume (optional)"
        // As the desktop card weighs them: the refusal first, the primary last.
        var refusals: [(button: Choice, title: String)] = []
        var decisions: [(button: Choice, title: String)] = []
        var primary: (button: Choice, title: String)?
        for action in strip?.actions ?? [] {
            switch action {
            case .clear: refusals.append((.clear, "Clear goal"))
            case .edit: decisions.append((.edit, "Edit goal"))
            case .resume: primary = text.isEmpty ? (.resume, "Resume") : (.answer, "Send and resume")
            case .pause: break
            }
        }
        buttons = refusals + decisions + (primary.map { [$0] } ?? [])
        canContinue = true
    }

    /// `SetChatGoal`'s action, objective and answer for `button`; nil for
    /// one that sends nothing.
    static func request(_ button: Choice, typed: String) -> (action: String, objective: String?, answer: String?)? {
        let text = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        switch button {
        case .resume: return ("resume", nil, nil)
        case .clear: return ("clear", nil, nil)
        case .answer: return ("answer", nil, text)
        case .save: return ("edit", text, nil)
        case .edit, .cancel: return nil
        }
    }
}

struct GoalNeedsCard: View {
    @Environment(AppModel.self) private var model
    let chat: Chat
    let requestId: String
    let ask: GoalAsk
    let source: String
    var at: Int64?
    var titleLines: Int?
    var link: NeedsCardLink?
    var linkId: String?
    var canAnswer: Bool

    @State private var typed = ""
    @State private var editing = false
    @State private var busy = false
    @State private var note: String?
    @FocusState private var fieldFocused: Bool

    var body: some View {
        let shape = GoalNeedsShape(ask: ask, editing: editing, typed: typed)
        NeedsYouCard(
            symbol: "flag", source: source, at: at, title: shape.title, titleLines: titleLines, link: link,
            linkId: linkId
        ) {
            VStack(alignment: .leading, spacing: 8) {
                if let detail = shape.detail { NeedsCardCopy(text: "Blocked: \(detail)") }
                if let note {
                    NeedsCardNote(text: note)
                        .accessibilityIdentifier("goal-card-note")
                }
            }
        } actions: {
            VStack(alignment: .leading, spacing: NeedsCardMetrics.buttonGap) {
                TextField(shape.field, text: $typed, axis: .vertical)
                    .font(Theme.sans(15, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1...5)
                    .padding(.horizontal, 14)
                    .frame(minHeight: Theme.decisionHeight)
                    .background(
                        Theme.groupedInset, in: .rect(cornerRadius: Theme.cardInsetRadius, style: .continuous)
                    )
                    .focused($fieldFocused)
                    .accessibilityIdentifier("goal-card-field")
                NeedsCardButtonRow {
                    ForEach(Array(shape.buttons.enumerated()), id: \.offset) { ix, entry in
                        button(entry, primary: ix == shape.buttons.count - 1, shape: shape)
                    }
                } stacked: {
                    ForEach(Array(shape.buttons.enumerated().reversed()), id: \.offset) { ix, entry in
                        button(entry, primary: ix == shape.buttons.count - 1, shape: shape)
                    }
                }
            }
            .disabled(!canAnswer || busy)
        }
    }

    private func button(
        _ entry: (button: GoalNeedsShape.Choice, title: String), primary: Bool, shape: GoalNeedsShape
    ) -> some View {
        NeedsCardButton(
            title: entry.title, kind: primary ? .primary : .secondary, busy: busy && primary,
            identifier: "goal-card-\(entry.button.rawValue)"
        ) {
            press(entry.button)
        }
        .disabled(primary && !shape.canContinue)
    }

    private func press(_ button: GoalNeedsShape.Choice) {
        switch button {
        case .edit:
            editing = true
            note = nil
            typed = ask.objective
            fieldFocused = true
            return
        case .cancel:
            editing = false
            typed = ""
            return
        default: break
        }
        guard let request = GoalNeedsShape.request(button, typed: typed) else { return }
        fieldFocused = false
        busy = true
        note = nil
        let deviceId = chat.deviceId
        let chatId = chat.id
        Task {
            do {
                let reply = try await model.setChatGoal(
                    deviceId: deviceId, chatId: chatId, action: request.action, objective: request.objective,
                    answer: request.answer)
                if reply.warning {
                    note = reply.reply
                } else {
                    editing = false
                    typed = ""
                }
            } catch {
                note = "The goal couldn't be changed. Please retry."
            }
            busy = false
        }
    }
}
