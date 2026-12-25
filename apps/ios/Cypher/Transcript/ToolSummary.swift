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

/// Maximum number of distinct top tool-category icons shown inside the
/// combined `.tools` cluster capsule (cypher-proto `SUMMARY_CLUSTER_MAX_ICONS`).
let summaryClusterMaxIcons = 3

/// What a structured summary-header capsule represents (cypher-proto
/// `SummaryItemKind`), so UI can distinguish tool-cluster and thought capsules
/// from failure and permission-outcome capsules.
enum ToolSummaryItemKind: String, Hashable, Decodable, Sendable {
    case tools
    case thought
    case failed
    case outside
    case blocked
    case denied

    /// Whether this item is a status or permission capsule (`failed`, `outside`,
    /// `blocked`, `denied`), rather than a tool-cluster or thought capsule.
    var isStatus: Bool {
        switch self {
        case .failed, .outside, .blocked, .denied: return true
        case .tools, .thought: return false
        }
    }

    /// The permission outcome for an outcome capsule, if any.
    var outcome: ToolPermission.Outcome? {
        switch self {
        case .outside: return .outside
        case .blocked: return .blocked
        case .denied: return .denied
        case .tools, .thought, .failed: return nil
        }
    }

    static func fromOutcome(_ outcome: ToolPermission.Outcome) -> Self {
        switch outcome {
        case .outside: return .outside
        case .blocked: return .blocked
        case .denied: return .denied
        // Allowed has no row in tool-summary-v1.json `outcomes`.
        case .allowed: return .tools
        }
    }
}

/// One compact frameless capsule in a run or tool-group summary header
/// (cypher-proto `SummaryItem`).
///
/// A `.tools` capsule carries up to `summaryClusterMaxIcons` top tool-category
/// icon ids (ranked by summed count descending, tie-broken by catalogue order)
/// plus the total counted tool calls; all other kinds carry a single icon.
/// UI omits the numeral when `count == 1`.
struct ToolSummaryItem: Hashable, Decodable, Sendable {
    let kind: ToolSummaryItemKind
    /// Canonical `icons` ids from `protocol/vectors/tool-display-v1.json`
    /// (`1...3` for `.tools`, `1` for all other kinds).
    let icons: [String]
    let count: Int
    /// Standalone human-readable label for accessibility (e.g.
    /// `"Ran 7 commands and 6 scripts · edited 1 file"`, `"15 thoughts"`,
    /// `"1 outside the sandbox"`).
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

/// Combined summary sentence and structured capsule items computed in a single
/// pass over `[ToolItem]` so callers (and memo caches) never run duplicate
/// `ToolCatalogue` counts or outcome scans.
struct ToolGroupSummaryBundle: Equatable, Sendable {
    let summary: String
    let items: [ToolSummaryItem]
}

/// Computes both `toolGroupSummary` and `toolGroupSummaryItems` in a single
/// pass over `tools` while preserving exact vector semantics.
func toolGroupSummaryBundle(_ tools: [ToolItem], thoughts: Int = 0) -> ToolGroupSummaryBundle {
    let catalogue = ToolCatalogue.shared
    let counts = toolGroupCounts(tools)
    let groupSegments = catalogue.segments(counts)

    // Aggregate counted tool groups by canonical icon id so groups sharing an
    // icon sum before top-K ranking.
    var iconBuckets: [(icon: String, count: Int, firstIx: Int)] = []
    var totalTools = 0
    for (groupIx, group) in catalogue.groups.enumerated() {
        guard let n = counts[group.id], n > 0 else { continue }
        totalTools += n
        if let ix = iconBuckets.firstIndex(where: { $0.icon == group.icon }) {
            iconBuckets[ix].count += n
        } else {
            iconBuckets.append((icon: group.icon, count: n, firstIx: groupIx))
        }
    }

    var segments = groupSegments
    var items: [ToolSummaryItem] = []

    if totalTools > 0 {
        iconBuckets.sort { a, b in
            if a.count != b.count { return a.count > b.count }
            return a.firstIx < b.firstIx
        }
        let topIcons = iconBuckets.prefix(summaryClusterMaxIcons).map(\.icon)
        let label = capitalizeJoined(groupSegments)
        items.append(
            ToolSummaryItem(kind: .tools, icons: topIcons, count: totalTools, label: label))
    }

    if thoughts > 0 {
        let label = thoughts == 1 ? "1 thought" : "\(thoughts) thoughts"
        segments.append(label)
        items.append(
            ToolSummaryItem(
                kind: .thought,
                icons: [ToolSummary.icons.thought],
                count: thoughts,
                label: label))
    }

    // Single pass for failure + permission outcome counts.
    var failed = 0
    var outcomeCounts = [Int](repeating: 0, count: ToolSummary.outcomes.count)
    let outcomes = ToolSummary.outcomes
    for tool in tools {
        if tool.isError && !tool.held {
            failed += 1
        }
        let outcome = tool.permission?.outcome
        let blockedFirst = tool.blockedFirst
        for (ix, row) in outcomes.enumerated() {
            if outcome == row.outcome || (row.blockedFirst == true && blockedFirst) {
                outcomeCounts[ix] += 1
            }
        }
    }

    if failed > 0 {
        let label = "\(failed) failed"
        segments.append(label)
        items.append(
            ToolSummaryItem(
                kind: .failed,
                icons: [ToolSummary.icons.failed],
                count: failed,
                label: label))
    }

    for (ix, row) in outcomes.enumerated() {
        let count = outcomeCounts[ix]
        if count > 0 {
            let label = "\(count) \(row.words)"
            segments.append(label)
            items.append(
                ToolSummaryItem(
                    kind: .fromOutcome(row.outcome),
                    icons: [row.icon],
                    count: count,
                    label: label))
        }
    }

    if segments.isEmpty {
        segments.append(tools.count == 1 ? "1 tool" : "\(tools.count) tools")
    }
    if items.isEmpty {
        items.append(
            ToolSummaryItem(
                kind: .tools,
                icons: [ToolSummary.icons.fallback],
                count: tools.count,
                label: tools.count == 1 ? "1 tool" : "\(tools.count) tools"))
    }

    return ToolGroupSummaryBundle(summary: capitalizeJoined(segments), items: items)
}

/// "Ran 3 commands · edited 2 files · 1 failed" (transcript.rs
/// tool_group_summary). A work run counts its thoughts before any failures,
/// then permission outcomes by protocol/vectors/tool-summary-v1.json
/// (cypher-proto `run_summary`).
func toolGroupSummary(_ tools: [ToolItem], thoughts: Int = 0) -> String {
    toolGroupSummaryBundle(tools, thoughts: thoughts).summary
}

/// Structured capsule items for a run or tool-group summary header
/// (`protocol/vectors/tool-summary-v1.json`, cypher-proto `run_summary_items`),
/// preserving exact counting semantics:
///
/// 1. Counted tool groups merge by canonical icon and collapse into one `.tools`
///    cluster capsule carrying up to `summaryClusterMaxIcons` top icons (count
///    desc, tie-broken by first-seen catalogue order) and the total counted calls.
/// 2. Followed by individual `.thought`, `.failed`, and outcome capsules when
///    non-zero.
/// 3. Falls back to `.tools` (`icons.fallback`, `"{n} tools"`) only when empty.
func toolGroupSummaryItems(_ tools: [ToolItem], thoughts: Int = 0) -> [ToolSummaryItem] {
    toolGroupSummaryBundle(tools, thoughts: thoughts).items
}
