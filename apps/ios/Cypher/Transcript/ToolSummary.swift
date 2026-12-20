// How a run's summary line and compact icon-strip items count what permission
// control did, read from protocol/vectors/tool-summary-v1.json (the app's copy
// is ToolSummary+Data.swift; cypher-proto `run_summary` & `run_summary_items`
// read the same file for the desktop): a denied call counts only as denied, a
// held call is not a failure, a blocked-then-escalated command still counts as
// blocked.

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

/// What a structured summary-header item represents (cypher-proto
/// `SummaryItemKind`), so UI can distinguish tool-group and thought counts
/// from failure and permission-outcome badges.
enum ToolSummaryItemKind: String, Hashable, Decodable, Sendable {
    case group
    case thought
    case failed
    case outside
    case blocked
    case denied

    /// Whether this item is a status or permission badge (`failed`, `outside`,
    /// `blocked`, `denied`), rather than a tool-group or thought count.
    var isStatus: Bool {
        switch self {
        case .failed, .outside, .blocked, .denied: return true
        case .group, .thought: return false
        }
    }

    /// The permission outcome for an outcome badge, if any.
    var outcome: ToolPermission.Outcome? {
        switch self {
        case .outside: return .outside
        case .blocked: return .blocked
        case .denied: return .denied
        case .group, .thought, .failed: return nil
        }
    }

    static func fromOutcome(_ outcome: ToolPermission.Outcome) -> Self {
        switch outcome {
        case .outside: return .outside
        case .blocked: return .blocked
        case .denied: return .denied
        // Allowed has no row in tool-summary-v1.json `outcomes`.
        case .allowed: return .group
        }
    }
}

/// One compact `[icon] count` entry in a run or tool-group summary header
/// (cypher-proto `SummaryItem`).
struct ToolSummaryItem: Hashable, Decodable, Sendable {
    let kind: ToolSummaryItemKind
    /// An `icons` id from `protocol/vectors/tool-display-v1.json`.
    let icon: String
    let count: Int
    /// Standalone human-readable label for accessibility (e.g. `"Ran 7 commands"`,
    /// `"15 thoughts"`, `"1 outside the sandbox"`). When multiple groups share an
    /// icon, their phrases are joined with `" · "`.
    let label: String
}

enum ToolSummary {
    struct Icons: Decodable, Sendable {
        let thought: String
        let failed: String
        let fallback: String
    }

    struct OutcomeRow: Decodable, Sendable {
        let outcome: ToolPermission.Outcome
        let words: String
        let icon: String
        /// The call also counts under its tool catalogue group.
        let countsKind: Bool
        /// Permission control held the call back: an error is not a failure.
        let held: Bool
        /// A row that folded a blocked sandboxed attempt counts here too.
        let blockedFirst: Bool?
    }

    private struct Table: Decodable, Sendable {
        let icons: Icons
        let outcomes: [OutcomeRow]
    }

    // The data is generated from the vector and tested to parse.
    private static let table: Table = try! JSONDecoder().decode(
        Table.self, from: Data(ToolSummaryData.json.utf8))

    static var icons: Icons { table.icons }
    static var outcomes: [OutcomeRow] { table.outcomes }

    static func row(_ outcome: ToolPermission.Outcome?) -> OutcomeRow? {
        guard let outcome else { return nil }
        return outcomes.first { $0.outcome == outcome }
    }
}

/// Per-group call counts, honouring `countsKind` and `distinctBy: "path"`
/// (cypher-proto `group_counts`): a file edited twice is one edited file.
private func toolGroupCounts(_ tools: [ToolItem]) -> [String: Int] {
    let catalogue = ToolCatalogue.shared
    var counts: [String: Int] = [:]
    var seen: Set<String> = []
    for tool in tools where ToolSummary.row(tool.permission?.outcome)?.countsKind ?? true {
        let group = tool.call.toolDisplay.group
        if catalogue.group(group)?.distinctBy == "path",
            ["writeFile", "editFile", "applyPatch"].contains(tool.call.tag),
            let path = tool.call.string("path")
        {
            guard seen.insert("\(group)\u{0}\(path)").inserted else { continue }
        }
        counts[group, default: 0] += 1
    }
    return counts
}

/// Segments joined with `" · "`, the first letter capitalised (cypher-proto
/// `capitalize_joined`).
private func capitalizeJoined(_ segments: [String]) -> String {
    let joined = segments.joined(separator: " · ")
    guard let first = joined.first else { return "" }
    return first.uppercased() + joined.dropFirst()
}

/// "Ran 3 commands · edited 2 files · 1 failed" (transcript.rs
/// tool_group_summary). A work run counts its thoughts before any failures,
/// then permission outcomes by protocol/vectors/tool-summary-v1.json
/// (cypher-proto `run_summary`).
func toolGroupSummary(_ tools: [ToolItem], thoughts: Int = 0) -> String {
    let counts = toolGroupCounts(tools)
    var segments = ToolCatalogue.shared.segments(counts)
    if thoughts > 0 { segments.append(thoughts == 1 ? "1 thought" : "\(thoughts) thoughts") }
    // A call permission control held back is not a failure; outcomes count
    // on their own, in the table's order.
    let failed = tools.filter { $0.isError && !$0.held }.count
    if failed > 0 { segments.append("\(failed) failed") }
    for row in ToolSummary.outcomes {
        let count = tools.filter {
            $0.permission?.outcome == row.outcome || (row.blockedFirst == true && $0.blockedFirst)
        }.count
        if count > 0 { segments.append("\(count) \(row.words)") }
    }
    if segments.isEmpty { segments.append(tools.count == 1 ? "1 tool" : "\(tools.count) tools") }
    return capitalizeJoined(segments)
}

/// Structured `[icon] count` items for a run or tool-group summary header
/// (`protocol/vectors/tool-summary-v1.json`, cypher-proto `run_summary_items`),
/// preserving exact counting semantics and collapsing duplicate icon ids in
/// first-seen order (summing counts and joining labels with `" · "`).
func toolGroupSummaryItems(_ tools: [ToolItem], thoughts: Int = 0) -> [ToolSummaryItem] {
    struct Pending {
        let kind: ToolSummaryItemKind
        let icon: String
        var count: Int
        var phrases: [String]
    }

    var pending: [Pending] = []
    func pushOrMerge(kind: ToolSummaryItemKind, icon: String, count: Int, phrase: String) {
        if let ix = pending.firstIndex(where: { $0.icon == icon }) {
            pending[ix].count += count
            pending[ix].phrases.append(phrase)
        } else {
            pending.append(Pending(kind: kind, icon: icon, count: count, phrases: [phrase]))
        }
    }

    let catalogue = ToolCatalogue.shared
    let counts = toolGroupCounts(tools)
    for group in catalogue.groups {
        guard let n = counts[group.id], n > 0 else { continue }
        let words = n == 1 ? group.one : group.many.replacingOccurrences(of: "{n}", with: "\(n)")
        pushOrMerge(kind: .group, icon: group.icon, count: n, phrase: "\(group.verb) \(words)")
    }
    if thoughts > 0 {
        pushOrMerge(
            kind: .thought,
            icon: ToolSummary.icons.thought,
            count: thoughts,
            phrase: thoughts == 1 ? "1 thought" : "\(thoughts) thoughts")
    }
    let failed = tools.filter { $0.isError && !$0.held }.count
    if failed > 0 {
        pushOrMerge(
            kind: .failed,
            icon: ToolSummary.icons.failed,
            count: failed,
            phrase: "\(failed) failed")
    }
    for row in ToolSummary.outcomes {
        let count = tools.filter {
            $0.permission?.outcome == row.outcome || (row.blockedFirst == true && $0.blockedFirst)
        }.count
        if count > 0 {
            pushOrMerge(
                kind: .fromOutcome(row.outcome),
                icon: row.icon,
                count: count,
                phrase: "\(count) \(row.words)")
        }
    }
    if pending.isEmpty {
        pushOrMerge(
            kind: .group,
            icon: ToolSummary.icons.fallback,
            count: tools.count,
            phrase: tools.count == 1 ? "1 tool" : "\(tools.count) tools")
    }
    return pending.map { item in
        ToolSummaryItem(
            kind: item.kind,
            icon: item.icon,
            count: item.count,
            label: capitalizeJoined(item.phrases))
    }
}
