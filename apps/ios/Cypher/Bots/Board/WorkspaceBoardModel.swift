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

/// The cards rendered in the tablet Workspace Mode left sidebar, in top-to-bottom
/// desktop parity order (`board.rs`), plus the compact utility strip.
enum WorkspaceBoardCard: String, CaseIterable, Hashable, Sendable {
    case needs
    case work
    case routines
    case projects
    case connections
    case utility

    /// Maps the currently open right-panel target to the sidebar card that owns
    /// it (`board.rs` `card_of`). Returns nil when the panel is closed or the
    /// open page is owned by the chat rather than a sidebar card.
    static func cardOf(
        _ target: RightDetailTarget?,
        threadKind: (String) -> BotThread? = { _ in nil }
    ) -> WorkspaceBoardCard? {
        guard let target else { return nil }
        switch target {
        case .history:
            return nil
        case .session:
            return .projects
        case .thread(let chatId, _):
            return cardOfThread(threadKind(chatId))
        case .botPage(_, let page):
            return cardOf(page: page)
        }
    }

    /// Maps a `BotPage` to the sidebar card that owns it.
    static func cardOf(page: BotPage) -> WorkspaceBoardCard? {
        switch page {
        case .overview, .topic:
            return nil
        case .needsYou, .approval, .asking:
            return .needs
        case .work, .workItem:
            return .work
        case .post(let entryId):
            return entryId.hasPrefix("routine-") ? .routines : .work
        case .routines, .routine, .routineForm:
            return .routines
        case .projects, .project:
            return .projects
        case .connections, .connection, .exchange, .connect:
            return .connections
        case .activity, .memory, .memoryFile, .decisions:
            return .utility
        }
    }

    /// Maps a hidden thread's `BotThread` kind to its owning card (`board.rs`).
    static func cardOfThread(_ thread: BotThread?) -> WorkspaceBoardCard {
        switch thread {
        case .routine?, .routineSession?:
            return .routines
        case .peer?:
            return .connections
        default:
            return .work
        }
    }

    /// Resolves which drawn card receives the subtle neutral elevated plate.
    /// Returns nil when nothing is open or the owning card is not drawn.
    static func focusedCard(
        wanted: WorkspaceBoardCard?,
        drawn: Set<WorkspaceBoardCard>
    ) -> WorkspaceBoardCard? {
        guard let wanted, drawn.contains(wanted) else { return nil }
        return wanted
    }
}
