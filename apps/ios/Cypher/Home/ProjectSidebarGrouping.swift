// Pure desktop-parity Sessions sidebar grouping model (ports
// `crates/ui/src/state/queries.rs` `sidebar_groups_with`,
// `crates/ui/src/shell/spaces/groups.rs` `group_chats` / `group_chats_by_device`,
// and `crates/ui/src/shell/spaces.rs` `GroupCard::inline_groups`).

import Foundation

/// What kind of top-level card a Sessions sidebar group represents.
enum ProjectSidebarCardKind: String, Hashable, Sendable {
    case space
    case quickChats
    case noProject
}

/// Summary of non-idle session statuses hidden inside a collapsed project card
/// or branch/worktree sub-group (`groups.rs` `StatusSummary`).
struct SidebarStatusSummary: Equatable, Sendable {
    var awaiting: Int = 0
    var working: Bool = false
    var completed: Int = 0

    var isEmpty: Bool {
        awaiting == 0 && !working && completed == 0
    }

    static func of(_ indicators: [ChatIndicator]) -> SidebarStatusSummary {
        var summary = SidebarStatusSummary()
        for indicator in indicators {
            switch indicator {
            case .awaitingInput:
                summary.awaiting += 1
            case .working:
                summary.working = true
            case .completed:
                summary.completed += 1
            case .errored, .idle:
                break
            }
        }
        return summary
    }
}

/// One branch, linked worktree, or (for multi-host Quick chats) device
/// sub-group inside a `ProjectSidebarCard` (`spaces.rs` `ChatGroup`).
struct BranchGroup: Identifiable, Equatable {
    /// Deterministic disclosure key scoped under its owning card.
    let id: String
    /// Visible label: trimmed branch name, `"Current checkout"` fallback, or
    /// device name when `isDeviceGroup` is true.
    let label: String
    /// Normalized actual branch name (nil when blank or for device groups).
    let branch: String?
    /// True when this checkout lives in a linked worktree (`cwd != space.path`).
    let isWorktree: Bool
    /// True for per-device sub-groups inside the Quick chats synthetic card.
    let isDeviceGroup: Bool
    /// Representative raw cwd for linked worktrees; nil for ordinary checkouts.
    let worktreePath: String?
    /// Normalized worktree path (trailing `/` and `\` stripped) used for identity.
    let normalizedWorktreePath: String?
    let chats: [Chat]
}

/// One collapsible card in the tablet Sessions sidebar: a real `Space`, or a
/// synthetic Quick chats / No project card when non-empty (`spaces.rs` `GroupCard`).
struct ProjectSidebarCard: Identifiable, Equatable {
    /// Stable card key (`"s:<spaceId>"`, `"sc"`, `"np"`).
    let key: String
    let kind: ProjectSidebarCardKind
    let title: String
    /// Owning space id for real projects; nil for synthetic cards.
    let spaceId: String?
    /// Owning space path for real projects; nil for synthetic cards.
    let spacePath: String?
    /// Primary host device id for real projects (or single-host synthetic cards).
    let deviceId: String?
    /// Human-readable device name for the card header.
    let deviceName: String
    /// True when the card's host device is unreachable (real spaces only).
    let isOffline: Bool
    /// Creation timestamp used for `SessionSort.date`.
    let createdAt: Int64
    /// Branch/worktree sub-groups (or per-device groups for Quick chats).
    let groups: [BranchGroup]

    var id: String { key }

    /// Desktop parity (`spaces.rs` `GroupCard::inline_groups`):
    /// - Empty card -> true
    /// - Lone ordinary checkout (or single-host Quick chats) -> true (omits sub-header)
    /// - Lone linked worktree -> false (keeps worktree header)
    /// - Multiple checkouts / devices -> false
    var inlineGroups: Bool {
        switch groups.count {
        case 0:
            return true
        case 1:
            return !groups[0].isWorktree
        default:
            return false
        }
    }

    /// Quiet inline branch suffix shown beside the project title when a single
    /// ordinary checkout is inlined (`group_cards.rs:505`).
    var inlineBranch: String? {
        guard kind != .quickChats, inlineGroups else { return nil }
        return groups.first?.branch
    }

    /// All chats inside this card in display order.
    var allChats: [Chat] {
        groups.flatMap(\.chats)
    }

    var chatCount: Int {
        groups.reduce(0) { $0 + $1.chats.count }
    }

    func contains(chatId: String) -> Bool {
        groups.contains { group in group.chats.contains { $0.id == chatId } }
    }
}

/// Complete grouped snapshot for the tablet Sessions sidebar.
struct ProjectSidebarSnapshot: Equatable {
    let cards: [ProjectSidebarCard]
    /// True only when visible projects/sessions span more than one host device
    /// (`group_cards.rs:69-76`).
    let showDevice: Bool
    /// True only when visible sessions mix more than one agent runtime.
    let showHarness: Bool

    /// Flattened visible session IDs in top-to-bottom sidebar display order
    /// (for `⌘⌥↓` / `⌘⌥↑` session stepping).
    var orderedSessionIds: [String] {
        cards.flatMap { card in card.groups.flatMap { $0.chats.map(\.id) } }
    }
}

enum ProjectSidebarGrouping {
    /// Desktop `groups.rs` `normalize_worktree_path`: strips trailing `/` and
    /// `\` while preserving leading/trailing spaces (which are valid path bytes).
    static func normalizeWorktreePath(_ path: String) -> String {
        var end = path.endIndex
        while end > path.startIndex {
            let prev = path.index(before: end)
            let ch = path[prev]
            if ch == "/" || ch == "\\" {
                end = prev
            } else {
                break
            }
        }
        return String(path[..<end])
    }

    /// Desktop `groups.rs` `is_worktree_cwd`: true when both `cwd` and
    /// `spacePath` are non-empty and differ after trailing-slash normalization.
    static func isWorktreeCwd(_ cwd: String?, spacePath: String?) -> Bool {
        guard let cwd, let spacePath, !cwd.isEmpty, !spacePath.isEmpty else { return false }
        return normalizeWorktreePath(cwd) != normalizeWorktreePath(spacePath)
    }

    /// Deterministic disclosure identity for a branch/worktree sub-group
    /// (`group_cards.rs` `branch_group_key`).
    static func branchGroupKey(
        cardKey: String,
        isWorktree: Bool,
        label: String,
        normalizedWorktreePath: String?
    ) -> String {
        "g:\(cardKey)/b:\(isWorktree):\(label):\(normalizedWorktreePath ?? "")"
    }

    /// Folds a card's chats into branch/worktree sub-groups in first-appearance
    /// order (`groups.rs` `group_chats`).
    static func groupChats(
        _ chats: [Chat],
        cardKey: String,
        spacePath: String?
    ) -> [BranchGroup] {
        struct Key: Hashable {
            let isWorktree: Bool
            let normalizedPath: String?
            let label: String
        }
        var groups: [BranchGroup] = []
        var indexByKey: [Key: Int] = [:]

        for chat in chats {
            let worktree = isWorktreeCwd(chat.cwd, spacePath: spacePath)
            let trimmedBranch = chat.branch?.trimmingCharacters(in: .whitespacesAndNewlines)
            let branch = trimmedBranch.flatMap { $0.isEmpty ? nil : $0 }
            let label = branch ?? "Current checkout"
            let normalizedPath = worktree ? chat.cwd.map(normalizeWorktreePath) : nil
            let key = Key(isWorktree: worktree, normalizedPath: normalizedPath, label: label)

            if let existing = indexByKey[key] {
                let current = groups[existing]
                groups[existing] = BranchGroup(
                    id: current.id,
                    label: current.label,
                    branch: current.branch,
                    isWorktree: current.isWorktree,
                    isDeviceGroup: false,
                    worktreePath: current.worktreePath,
                    normalizedWorktreePath: current.normalizedWorktreePath,
                    chats: current.chats + [chat]
                )
            } else {
                indexByKey[key] = groups.count
                let groupId = branchGroupKey(
                    cardKey: cardKey,
                    isWorktree: worktree,
                    label: label,
                    normalizedWorktreePath: normalizedPath
                )
                groups.append(
                    BranchGroup(
                        id: groupId,
                        label: label,
                        branch: branch,
                        isWorktree: worktree,
                        isDeviceGroup: false,
                        worktreePath: worktree ? chat.cwd : nil,
                        normalizedWorktreePath: normalizedPath,
                        chats: [chat]
                    )
                )
            }
        }
        return groups
    }

    /// Folds Quick chats by host device in first-appearance order
    /// (`groups.rs` `group_chats_by_device`). A single host yields one group
    /// with `isWorktree == false`, which the card then renders inline.
    static func groupChatsByDevice(
        _ chats: [Chat],
        cardKey: String,
        deviceName: (String) -> String
    ) -> [BranchGroup] {
        var groups: [BranchGroup] = []
        var indexByDevice: [String: Int] = [:]

        for chat in chats {
            if let existing = indexByDevice[chat.deviceId] {
                let current = groups[existing]
                groups[existing] = BranchGroup(
                    id: current.id,
                    label: current.label,
                    branch: nil,
                    isWorktree: false,
                    isDeviceGroup: true,
                    worktreePath: nil,
                    normalizedWorktreePath: nil,
                    chats: current.chats + [chat]
                )
            } else {
                indexByDevice[chat.deviceId] = groups.count
                let name = deviceName(chat.deviceId)
                groups.append(
                    BranchGroup(
                        id: "g:\(cardKey)/d:\(chat.deviceId)",
                        label: name,
                        branch: nil,
                        isWorktree: false,
                        isDeviceGroup: true,
                        worktreePath: nil,
                        normalizedWorktreePath: nil,
                        chats: [chat]
                    )
                )
            }
        }
        return groups
    }

    /// Search matching for a session: every whitespace-separated word of `query`
    /// must match the title, preview, branch, project name, or device name.
    static func matches(
        _ chat: Chat,
        query: String,
        project: String?,
        device: String
    ) -> Bool {
        let words = query.split(whereSeparator: \.isWhitespace)
        guard !words.isEmpty else { return true }
        let haystack = [
            chat.displayTitle,
            chat.lastMessagePreview ?? "",
            chat.branch ?? "",
            project ?? "",
            device,
        ]
        return words.allSatisfy { word in
            haystack.contains { $0.localizedStandardContains(word) }
        }
    }

    /// Search matching for an empty project card (project name or host device).
    static func matchesSpace(_ space: Space, query: String, device: String) -> Bool {
        let words = query.split(whereSeparator: \.isWhitespace)
        guard !words.isEmpty else { return true }
        let haystack = [space.displayName, device]
        return words.allSatisfy { word in
            haystack.contains { $0.localizedStandardContains(word) }
        }
    }

    /// Builds the complete desktop-parity project-grouped snapshot for the
    /// tablet Sessions sidebar.
    static func build(
        spaces: [Space],
        activeChats: [Chat],
        options: SessionListOptions,
        query: String = "",
        now: Int64,
        indicator: (Chat) -> ChatIndicator,
        deviceName: (String) -> String,
        deviceOnline: (String) -> Bool
    ) -> ProjectSidebarSnapshot {
        let searching = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        var effectiveOptions = options
        if searching {
            // Search looks past the recency window, matching HomeView.
            effectiveOptions.activeWithinMins = nil
        }

        let spaceById = Dictionary(uniqueKeysWithValues: spaces.map { ($0.id, $0) })
        let sortedChats = sortActive(activeChats)

        // Bucket active chats into live spaces, Quick chats, and No project,
        // applying search and view-menu filters.
        let cutoff = effectiveOptions.cutoff(now: now)
        var chatsBySpace: [String: [Chat]] = [:]
        var quickChats: [Chat] = []
        var noProjectChats: [Chat] = []

        for chat in sortedChats {
            guard effectiveOptions.keeps(chat, cutoff: cutoff, indicator: indicator(chat)) else {
                continue
            }
            let space = chat.spaceId.flatMap { spaceById[$0] }
            if searching {
                let device = deviceName(chat.deviceId)
                guard matches(chat, query: query, project: space?.displayName, device: device) else {
                    continue
                }
            }
            if let space {
                chatsBySpace[space.id, default: []].append(chat)
            } else if chat.isScratch {
                quickChats.append(chat)
            } else {
                noProjectChats.append(chat)
            }
        }

        struct RawCard {
            let key: String
            let kind: ProjectSidebarCardKind
            let title: String
            let spaceId: String?
            let spacePath: String?
            let deviceId: String?
            let deviceName: String
            let isOffline: Bool
            let createdAt: Int64
            let newestActivity: Int64?
            var chats: [Chat]
        }

        var rawCards: [RawCard] = []

        // 1. Real spaces: respect device filter, recency cutoff for empty spaces,
        // and search query for empty spaces.
        for space in spaces {
            if let deviceFilter = effectiveOptions.device, space.deviceId != deviceFilter {
                continue
            }
            let chats = chatsBySpace[space.id] ?? []
            let device = deviceName(space.deviceId)
            if chats.isEmpty {
                if searching {
                    guard matchesSpace(space, query: query, device: device) else { continue }
                } else if let cutoff, space.createdAt < cutoff {
                    continue
                }
            }
            let newest = chats.first.map { $0.lastMessageAt ?? $0.createdAt }
            rawCards.append(
                RawCard(
                    key: "s:\(space.id)",
                    kind: .space,
                    title: space.displayName,
                    spaceId: space.id,
                    spacePath: space.path,
                    deviceId: space.deviceId,
                    deviceName: device,
                    isOffline: !deviceOnline(space.deviceId),
                    createdAt: space.createdAt,
                    newestActivity: newest,
                    chats: chats
                )
            )
        }

        // 2. Synthetic Quick chats card when non-empty.
        if !quickChats.isEmpty {
            let first = quickChats[0]
            let hosts = Set(quickChats.map(\.deviceId))
            let singleDeviceId = hosts.count == 1 ? first.deviceId : nil
            rawCards.append(
                RawCard(
                    key: "sc",
                    kind: .quickChats,
                    title: "Quick chats",
                    spaceId: nil,
                    spacePath: nil,
                    deviceId: singleDeviceId,
                    deviceName: singleDeviceId.map(deviceName) ?? "",
                    isOffline: false,
                    createdAt: quickChats.map(\.createdAt).max() ?? first.createdAt,
                    newestActivity: first.lastMessageAt ?? first.createdAt,
                    chats: quickChats
                )
            )
        }

        // 3. Synthetic No project card when non-empty.
        if !noProjectChats.isEmpty {
            let first = noProjectChats[0]
            let hosts = Set(noProjectChats.map(\.deviceId))
            let singleDeviceId = hosts.count == 1 ? first.deviceId : nil
            rawCards.append(
                RawCard(
                    key: "np",
                    kind: .noProject,
                    title: "No project",
                    spaceId: nil,
                    spacePath: nil,
                    deviceId: singleDeviceId,
                    deviceName: singleDeviceId.map(deviceName) ?? "",
                    isOffline: false,
                    createdAt: noProjectChats.map(\.createdAt).max() ?? first.createdAt,
                    newestActivity: first.lastMessageAt ?? first.createdAt,
                    chats: noProjectChats
                )
            )
        }

        // Baseline activity order: non-empty cards by newest chat activity desc,
        // then empty spaces deterministically by name / device / path / id.
        let busyCards = rawCards.filter { $0.newestActivity != nil }.sorted { a, b in
            let ta = a.newestActivity ?? Int64.min
            let tb = b.newestActivity ?? Int64.min
            if ta != tb { return ta > tb }
            return a.key < b.key
        }
        let emptyCards = rawCards.filter { $0.newestActivity == nil }.sorted { a, b in
            let na = a.title.lowercased()
            let nb = b.title.lowercased()
            if na != nb { return na < nb }
            if a.deviceName != b.deviceName { return a.deviceName < b.deviceName }
            let pa = a.spacePath ?? ""
            let pb = b.spacePath ?? ""
            if pa != pb { return pa < pb }
            return a.key < b.key
        }
        var ordered = busyCards + emptyCards

        // Apply sort to cards (stable so ties preserve activity order).
        switch effectiveOptions.sort {
        case .activity:
            break
        case .name:
            ordered = stableSort(ordered) { a, b in
                let na = a.title.lowercased()
                let nb = b.title.lowercased()
                if na != nb { return na < nb }
                return a.deviceName.lowercased() < b.deviceName.lowercased()
            }
        case .device:
            ordered = stableSort(ordered) {
                $0.deviceName.lowercased() < $1.deviceName.lowercased()
            }
        case .date:
            ordered = stableSort(ordered) { $0.createdAt > $1.createdAt }
        }

        // Apply sort to each card's chats.
        for ix in ordered.indices {
            switch effectiveOptions.sort {
            case .activity, .device:
                break
            case .name:
                ordered[ix].chats = stableSort(ordered[ix].chats) {
                    ($0.title ?? "").lowercased() < ($1.title ?? "").lowercased()
                }
            case .date:
                ordered[ix].chats = stableSort(ordered[ix].chats) { $0.createdAt > $1.createdAt }
            }
        }

        if effectiveOptions.reversed {
            ordered.reverse()
            if effectiveOptions.sort != .device {
                for ix in ordered.indices {
                    ordered[ix].chats.reverse()
                }
            }
        }

        // Compute `showDevice` and `showHarness` across every visible card/session.
        var hosts = Set<String>()
        var harnesses = Set<String>()
        for card in ordered {
            if let deviceId = card.deviceId { hosts.insert(deviceId) }
            for chat in card.chats {
                hosts.insert(chat.deviceId)
                if let harness = chat.config?.harness {
                    harnesses.insert(harness)
                }
            }
        }

        // Materialize branch/worktree (or device) sub-groups for each card.
        let cards = ordered.map { card -> ProjectSidebarCard in
            let groups: [BranchGroup]
            if card.kind == .quickChats {
                groups = groupChatsByDevice(card.chats, cardKey: card.key, deviceName: deviceName)
            } else {
                groups = groupChats(card.chats, cardKey: card.key, spacePath: card.spacePath)
            }
            return ProjectSidebarCard(
                key: card.key,
                kind: card.kind,
                title: card.title,
                spaceId: card.spaceId,
                spacePath: card.spacePath,
                deviceId: card.deviceId,
                deviceName: card.deviceName,
                isOffline: card.isOffline,
                createdAt: card.createdAt,
                groups: groups
            )
        }

        return ProjectSidebarSnapshot(
            cards: cards,
            showDevice: hosts.count > 1,
            showHarness: harnesses.count > 1
        )
    }

    /// Filters archived sessions for the tablet sidebar's collapsible Archived
    /// shelf, respecting device filter and search query (title, preview, branch,
    /// project name, device name).
    static func archivedMatches(
        archivedChats: [Chat],
        spaces: [Space],
        query: String,
        deviceFilter: String? = nil,
        deviceName: (String) -> String
    ) -> [Chat] {
        let spaceById = Dictionary(uniqueKeysWithValues: spaces.map { ($0.id, $0) })
        let searching = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        return archivedChats.filter { chat in
            if let deviceFilter, chat.deviceId != deviceFilter { return false }
            guard searching else { return true }
            let project = chat.spaceId.flatMap { spaceById[$0]?.displayName }
            return matches(chat, query: query, project: project, device: deviceName(chat.deviceId))
        }
    }

    private static func stableSort<T>(_ items: [T], by less: (T, T) -> Bool) -> [T] {
        items.enumerated().sorted { a, b in
            if less(a.element, b.element) { return true }
            if less(b.element, a.element) { return false }
            return a.offset < b.offset
        }.map(\.element)
    }
}
