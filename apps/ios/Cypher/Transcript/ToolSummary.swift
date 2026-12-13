// How a run's summary line counts what permission control did, read from
// protocol/vectors/tool-summary-v1.json (the app's copy is
// ToolSummary+Data.swift; cypher-proto `run_summary` reads the same file for
// the desktop): a denied call counts only as denied, a held call is not a
// failure, a blocked-then-escalated command still counts as blocked.

import Foundation

enum ToolSummary {
    struct OutcomeRow: Decodable {
        let outcome: ToolPermission.Outcome
        let words: String
        /// The call also counts under its tool catalogue group.
        let countsKind: Bool
        /// Permission control held the call back: an error is not a failure.
        let held: Bool
        /// A row that folded a blocked sandboxed attempt counts here too.
        let blockedFirst: Bool?
    }

    private struct Table: Decodable {
        let outcomes: [OutcomeRow]
    }

    static let outcomes: [OutcomeRow] =
        (try? JSONDecoder().decode(Table.self, from: Data(ToolSummaryData.json.utf8)).outcomes) ?? []

    static func row(_ outcome: ToolPermission.Outcome?) -> OutcomeRow? {
        guard let outcome else { return nil }
        return outcomes.first { $0.outcome == outcome }
    }
}
