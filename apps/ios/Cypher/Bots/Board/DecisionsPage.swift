// A workspace's Decisions page (docs/design/workspace-segments.md §6.4):
// what the owner settled, as its agent recorded it, newest first — each
// with its date and the owner's own words, the message it came from, and
// Edit / Undo (an undone one waits under "Undone" with Restore). One a
// later decision replaced sits folded under it. No add button: the owner
// tells the agent. Edits and undos are the row's two owner fields, written
// in place (WorkspaceStore+Bots.swift).

import SwiftUI

struct DecisionsPage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openBotPage) private var openPage
    let botId: String
    /// One topic's decisions only.
    var segmentId: String?

    @State private var runner = BotActionRunner()
    @State private var editing: TopicDecision?
    @State private var text = ""
    @State private var showUndone = false

    var body: some View {
        let page = DecisionsPageModel(model.botRecords.decisions, botId: botId, segmentId: segmentId)
        BotPageList(title: "Decisions", symbol: "flag") {
            if let segmentId {
                Section {
                    Text("In \(model.botRecords.segments.first { $0.id == segmentId }?.cardTitle ?? "this topic")")
                        .foregroundStyle(Theme.textMuted)
                }
                .groupedRowStyle()
            }
            Section {
                ForEach(page.active) { item in
                    DecisionRow(decision: item.decision)
                        .swipeActions(edge: .trailing) {
                            Button("Undo") { undo(item.decision, true) }
                        }
                        .contextMenu { actions(item.decision) }
                    if !item.replaced.isEmpty {
                        DisclosureGroup(
                            item.replaced.count == 1
                                ? "Replaced 1 earlier decision" : "Replaced \(item.replaced.count) earlier decisions"
                        ) {
                            ForEach(item.replaced) { DecisionRow(decision: $0).opacity(0.7) }
                        }
                        .font(Theme.sans(13))
                        .foregroundStyle(Theme.textMuted)
                        .tint(Theme.textMuted)
                    }
                }
            }
            .groupedRowStyle()
            if !page.undone.isEmpty {
                Section {
                    DisclosureGroup("Undone (\(page.undone.count))", isExpanded: $showUndone) {
                        ForEach(page.undone) { decision in
                            DecisionRow(decision: decision)
                                .swipeActions(edge: .trailing) {
                                    Button("Restore") { undo(decision, false) }
                                }
                                .contextMenu {
                                    Button("Restore", systemImage: "arrow.uturn.backward") { undo(decision, false) }
                                }
                        }
                    }
                    .tint(Theme.textMuted)
                    .accessibilityIdentifier("decisions-undone")
                }
                .groupedRowStyle()
            }
        }
        .overlay {
            if page.isEmpty {
                BotEmptyState(
                    symbol: "flag",
                    title: "Nothing decided yet",
                    hint: "When you settle something in the chat, the agent records it here in your words.")
            }
        }
        .alert("Edit Decision", isPresented: Binding(get: { editing != nil }, set: { if !$0 { editing = nil } })) {
            TextField("What was decided", text: $text)
            Button("Cancel", role: .cancel) { editing = nil }
            Button("Save") { save() }
        } message: {
            Text("The agent sees your wording from its next turn on.")
        }
        .botActionAlert(runner)
    }

    @ViewBuilder private func actions(_ decision: TopicDecision) -> some View {
        if decision.entryId != nil {
            Button("Open Message", systemImage: "text.bubble") {
                openPage?(.topic(decision.segmentId, entryId: decision.entryId))
            }
        }
        Button("Edit", systemImage: "pencil") {
            text = decision.shownText
            editing = decision
        }
        Button("Undo", systemImage: "arrow.uturn.backward") { undo(decision, true) }
    }

    private func undo(_ decision: TopicDecision, _ undone: Bool) {
        runner.run { try await model.workspaceData().undoDecision(decisionId: decision.id, undone: undone) }
    }

    private func save() {
        guard let decision = editing else { return }
        let text = self.text
        editing = nil
        runner.run { try await model.workspaceData().editDecision(decisionId: decision.id, text: text) }
    }
}

/// One decision: what was decided, the owner's words, and when.
struct DecisionRow: View {
    let decision: TopicDecision

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(decision.shownText)
                .font(Theme.sans(15))
                .foregroundStyle(decision.isActive ? Theme.text : Theme.textMuted)
            Text("\u{201C}\(decision.words.trimmingCharacters(in: .whitespacesAndNewlines))\u{201D}")
                .font(Theme.sans(13))
                .foregroundStyle(Theme.textMuted)
            Text(meta)
                .font(Theme.sans(12))
                .foregroundStyle(Theme.textFaint)
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("decision-\(decision.id)")
    }

    private var meta: String {
        var parts = [BotTime.past(decision.at)]
        if decision.source == .summary { parts.append("from the topic's summary") }
        if decision.edit != nil { parts.append("edited") }
        return parts.joined(separator: " · ")
    }
}
