// Pure models shared by the tablet Workspace Mode left sidebar and tests:
// in-place `N more` / `Show less` row slicing (`board.rs` `short_rows`,
// `CARD_SHORT = 3`) and focused-card ownership mapping (`board.rs` `card_of`
// and `focused_card`).

import Foundation

/// Result of slicing a card's list before its in-place `N more` / `Show less`
/// toggle (`crates/ui/src/shell/bots/board.rs` `short_rows`).
struct BoardShortSlice<Item> {
    /// Rows currently visible in the card.
    let visible: [Item]
    /// How many settled rows the short view hides (`0` when all rows already
    /// fit within the short cap, so no toggle is shown).
    let hiddenCount: Int
    /// Whether the list is currently expanded in place.
    let isExpanded: Bool

    /// Whether the card should show the plain `N more` / `Show less` toggle.
    var showsToggle: Bool { hiddenCount > 0 }

    /// Plain text label for the toggle row, or nil when nothing is hidden.
    var toggleLabel: String? {
        guard hiddenCount > 0 else { return nil }
        return isExpanded ? "Show less" : "\(hiddenCount) more"
    }
}

extension BoardShortSlice: Equatable where Item: Equatable {}

/// Pure helper implementing desktop `board.rs` `short_rows` (`CARD_SHORT = 3`):
/// live items always stay visible in order, followed by the first `shortLimit`
/// settled items until expanded in place.
enum BoardShortList {
    /// Desktop `CARD_SHORT`: settled rows shown before `N more`.
    static let defaultShortLimit = 3
    /// Desktop `needs.rs` `CARD_ROWS`: Needs you rows shown before `N more`.
    static let needsShortLimit = 5

    static func slice<Item>(
        _ items: [Item],
        shortLimit: Int = defaultShortLimit,
        expanded: Bool = false,
        isLive: (Item) -> Bool
    ) -> BoardShortSlice<Item> {
        let limit = max(0, shortLimit)
        var settled = 0
        var shortKept: [Item] = []
        shortKept.reserveCapacity(items.count)
        for item in items {
            if isLive(item) {
                shortKept.append(item)
            } else {
                settled += 1
                if settled <= limit {
                    shortKept.append(item)
                }
            }
        }
        let hiddenCount = items.count - shortKept.count
        return BoardShortSlice(
            visible: expanded ? items : shortKept,
            hiddenCount: hiddenCount,
            isExpanded: expanded
        )
    }
}

/// Desktop `work.rs` `work_card` projection: running orchestrations (newest
/// start first) + approved plans waiting to start (oldest decision first), then
/// ended work (newest end first; rejected/cancelled plans hidden until expanded
/// via `"N more"`). Plans still awaiting approval live in `Needs you`, never here.
struct WorkspaceWorkCardSnapshot: Equatable {
    let live: [BotWork]
    let ended: [BotWork]
    let hiddenCount: Int
    let isExpanded: Bool

    var isEmpty: Bool { live.isEmpty && ended.isEmpty && hiddenCount == 0 }

    var toggleLabel: String? {
        guard hiddenCount > 0 else { return nil }
        return isExpanded ? "Show less" : "\(hiddenCount) more"
    }

    static func build(
        _ items: [BotWork],
        shortLimit: Int = BoardShortList.defaultShortLimit,
        expanded: Bool
    ) -> WorkspaceWorkCardSnapshot {
        var running: [BotWork] = []
        var waiting: [BotWork] = []
        var ended: [BotWork] = []
        for work in items {
            switch work.state {
            case .running:
                running.append(work)
            case .proposed:
                if work.decision?.approve == true {
                    waiting.append(work)
                }
            default:
                ended.append(work)
            }
        }
        running.sort { ($0.startedAt ?? $0.createdAt) > ($1.startedAt ?? $1.createdAt) }
        waiting.sort { ($0.decision?.at ?? $0.createdAt) < ($1.decision?.at ?? $1.createdAt) }
        ended.sort { ($0.endedAt ?? $0.createdAt) > ($1.endedAt ?? $1.createdAt) }

        let shortEnded = Array(ended.filter { $0.state != .cancelled }.prefix(max(0, shortLimit)))
        let hidden = max(0, ended.count - shortEnded.count)
        return WorkspaceWorkCardSnapshot(
            live: running + waiting,
            ended: expanded ? ended : shortEnded,
            hiddenCount: hidden,
            isExpanded: expanded)
    }
}

/// The two-zone sections rendered in the tablet/Duo Workspace Mode left
/// sidebar (`crates/ui/src/shell/bots/board.rs`):
/// - Upper Zone: `needs` (aggregated Needs you), `topics` (open Topics +
///   shallow 2-level `Work` / topic-scoped `Routine` spine)
/// - Lower Zone (Workspace Base): `routines` (standing routines), `projects`,
///   `connections`, `history` (archived topics & executed work).
enum WorkspaceBoardCard: String, CaseIterable, Hashable, Sendable {
    case needs
    case topics
    case routines
    case projects
    case connections
    case history

    /// Maps the currently open right-panel target to the sidebar section that
    /// owns it (`board.rs` `card_of`). Returns nil when the panel is closed or
    /// the open page is owned by the chat rather than a sidebar section.
    static func cardOf(
        _ target: RightDetailTarget?,
        threadKind: (String) -> BotThread? = { _ in nil },
        isScopedRoutine: (String) -> Bool = { _ in false }
    ) -> WorkspaceBoardCard? {
        guard let target else { return nil }
        switch target {
        case .history:
            return .history
        case .session:
            return .projects
        case .thread(let chatId, _):
            return cardOfThread(threadKind(chatId), isScopedRoutine: isScopedRoutine)
        case .botPage(_, let page):
            return cardOf(page: page, isScopedRoutine: isScopedRoutine)
        case .artifact:
            return nil
        }
    }

    /// Maps a `BotPage` to the sidebar section that owns it (`board.rs` `card_of`).
    static func cardOf(
        page: BotPage,
        isScopedRoutine: (String) -> Bool = { _ in false }
    ) -> WorkspaceBoardCard? {
        switch page {
        case .overview, .decisions, .memory, .memoryFile:
            return nil
        case .topic, .history:
            return .history
        case .needsYou, .approval, .asking:
            return .needs
        case .work, .workItem, .activity:
            return .topics
        case .post(let entryId):
            return entryId.hasPrefix("routine-") ? .routines : .topics
        case .routine(let id):
            return isScopedRoutine(id) ? .topics : .routines
        case .routines, .routineForm:
            return .routines
        case .projects, .project:
            return .projects
        case .connections, .connection, .exchange, .connect:
            return .connections
        }
    }

    /// Maps a hidden thread's `BotThread` kind to its owning section (`board.rs`).
    static func cardOfThread(
        _ thread: BotThread?,
        isScopedRoutine: (String) -> Bool = { _ in false }
    ) -> WorkspaceBoardCard {
        switch thread {
        case .routine(let id)?, .routineSession(let id)?:
            return isScopedRoutine(id) ? .topics : .routines
        case .peer?:
            return .connections
        case .segment?:
            return .history
        default:
            return .topics
        }
    }

    /// Resolves which drawn section receives the subtle neutral elevated plate.
    /// Returns nil when nothing is open or the owning section is not drawn.
    static func focusedCard(
        wanted: WorkspaceBoardCard?,
        drawn: Set<WorkspaceBoardCard>
    ) -> WorkspaceBoardCard? {
        guard let wanted, drawn.contains(wanted) else { return nil }
        return wanted
    }
}
