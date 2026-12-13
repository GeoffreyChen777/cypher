// How a run's summary line counts what permission control did, read from
// protocol/vectors/tool-summary-v1.json (the app's copy is
// ToolSummary+Data.swift; cypher-proto `run_summary` reads the same file for
// the desktop): a denied call counts only as denied, a held call is not a
// failure, a blocked-then-escalated command still counts as blocked.

import Foundation

extension RenderToolCall {
    /// The call only launched work that runs on after it returned (a
    /// background subagent): its catalogue row keeps the bool field
    /// `async` and the call carries it true, read from the kept name and
    /// then the row's `from` names, first present wins. Its chip reads
    /// "Started", not done (view `launched_in_background`, audit A14a;
    /// tool-summary-v1.json `background`).
    var launchedInBackground: Bool {
        guard let row = ToolCatalogue.shared.row(key: toolDisplay.row) else { return false }
        return (row.keep ?? []).filter { $0.field == "async" }.contains { spec in
            let value = ([spec.field] + (spec.from ?? [])).lazy.compactMap { input[$0] }.first
            if case .bool(true)? = value { return true }
            return false
        }
    }
}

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
