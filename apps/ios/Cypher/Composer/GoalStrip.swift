// The goal strip above the composer (docs/design/commands.md §3.8): the
// chat's goal as its host keeps it in the chat doc (`meta.goal`), with
// Pause, Resume, Edit and Clear (`SetChatGoal` on the host). The rule of what
// it shows is protocol/vectors/goal-strip-v1.json, run here and by the
// desktop (crates/ui/src/composer/goal.rs).

import SwiftUI

enum GoalAction: String, CaseIterable, Sendable {
    case resume, pause, edit, clear

    var label: String {
        switch self {
        case .resume: "Resume"
        case .pause: "Pause"
        case .edit: "Edit"
        case .clear: "Clear"
        }
    }
}

struct GoalStrip: Equatable, Sendable {
    var objective: String
    var status: String
    var detail: String?
    var actions: [GoalAction]

    /// The strip for one frame (`{goal, status?}`); nil: no goal. The phone
    /// reads the goal from the doc, which carries no status line, so its
    /// status is the goal's own word (the vector's "older host" case).
    static func from(frame: [String: Any]) -> GoalStrip? {
        guard let goal = frame["goal"] as? [String: Any] else { return nil }
        let status = goal["status"] as? String ?? ""
        let waiting = (goal["waiting"] as? [String: Any])?["reason"] as? String
        let objective = (goal["objective"] as? String ?? "")
            .split(whereSeparator: { $0.isWhitespace }).joined(separator: " ")
        let (detail, actions): (String?, [GoalAction]) =
            switch status {
            case "complete": (goal["summary"] as? String, [.clear])
            case "active" where waiting != nil: (waiting, [.resume, .pause, .edit, .clear])
            case "active": (nil, [.pause, .edit, .clear])
            default: (goal["stoppedReason"] as? String, [.resume, .edit, .clear])
            }
        return GoalStrip(
            objective: objective, status: frame["status"] as? String ?? status, detail: detail,
            actions: actions)
    }

    /// The strip for the doc's `meta.goal` JSON.
    static func from(metaJSON: String?) -> GoalStrip? {
        guard let metaJSON, let goal = try? JSONSerialization.jsonObject(with: Data(metaJSON.utf8)) else {
            return nil
        }
        return from(frame: ["goal": goal])
    }
}

struct GoalStripView: View {
    let strip: GoalStrip
    let onAction: (GoalAction) -> Void

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "flag")
                .font(.system(size: 13))
                .foregroundStyle(Theme.textMuted)
            VStack(alignment: .leading, spacing: 2) {
                Text(strip.objective)
                    .font(Theme.sans(13))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Text(strip.detail.map { "\(strip.status) · \($0)" } ?? strip.status)
                    .font(Theme.sans(11))
                    .foregroundStyle(Theme.textMuted)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            ForEach(strip.actions, id: \.self) { action in
                Button(action.label) { onAction(action) }
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textMuted)
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("goal-\(action.rawValue)")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(RoundedRectangle(cornerRadius: 12).stroke(Theme.textMuted.opacity(0.25)))
        .padding(.horizontal, 16)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("goal-strip")
    }
}
