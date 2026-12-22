// Desktop-parity Sessions Mode left sidebar for tablet/Duo tiers
// (`crates/ui/src/shell/spaces/group_cards.rs` & `groups.rs`): compact search
// + view-menu/compose header controls over collapsible Project cards with
// Branch/Worktree sub-groups (inlining lone ordinary checkouts, hairline rail
// on nested checkouts), Quick chats & No project synthetic cards, neutral
// focused card plate, and a collapsible Archived shelf.

import SwiftUI

struct ProjectSidebarList<ComposeMenu: View>: View {
    @Environment(AppModel.self) private var model
    @StoredSessionListOptions private var listOptions

    let selectedRoute: Route?
    @Binding var query: String
    var searchFocused: FocusState<Bool>.Binding
    let searchRequests: Int
    @Binding var pendingSearchFocus: Bool
    let actions: SessionActions
    let onOpen: (Route) -> Void
    let onNewSpace: () -> Void
    @ViewBuilder var composeMenu: ComposeMenu

    @State private var collapsedProjects: Set<String> = []
    @State private var collapsedBranches: Set<String> = []
    @State private var archivedOpen = false
    @State private var archivedShown = ProjectSidebarList.archivedInitialCount

    private static var archivedInitialCount: Int { 10 }
    private static var archivedPageSize: Int { 25 }

    private var searching: Bool {
        !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var effectiveOptions: SessionListOptions {
        var options = listOptions
        if let device = options.device, !model.devices.contains(where: { $0.id == device }) {
            options.device = nil
        }
        if searching {
            options.activeWithinMins = nil
        }
        return options
    }

    var body: some View {
        let options = effectiveOptions
        let snapshot = ProjectSidebarGrouping.build(
            spaces: model.spaces,
            activeChats: model.activeChats,
            options: options,
            query: query,
            now: nowMs(),
            indicator: model.indicator(for:),
            deviceName: model.deviceName,
            deviceOnline: model.deviceOnline
        )
        let archived = ProjectSidebarGrouping.archivedMatches(
            archivedChats: model.archivedChats(),
            spaces: model.spaces,
            query: query,
            deviceFilter: options.device,
            deviceName: model.deviceName
        )
        let isTotallyEmpty = model.spaces.isEmpty && model.activeChats.isEmpty && archived.isEmpty

        VStack(spacing: 0) {
            if !isTotallyEmpty {
                controlsBar
                Rectangle()
                    .fill(Theme.border.opacity(0.65))
                    .frame(height: 0.5)
            }

            if isTotallyEmpty {
                emptyProjectsState
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 8) {
                        if snapshot.cards.isEmpty && archived.isEmpty {
                            filteredOrSearchEmptyState(options: options)
                        } else {
                            ForEach(snapshot.cards) { card in
                                projectCard(card, showDevice: snapshot.showDevice, showHarness: snapshot.showHarness)
                            }
                            if !archived.isEmpty {
                                archivedShelf(archived)
                            }
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.top, 8)
                    .padding(.bottom, 14)
                }
                .scrollIndicators(.hidden)
                .scrollDismissesKeyboard(.immediately)
            }
        }
        .background(Theme.surface)
        .onChange(of: searchRequests) { _, _ in
            activateSearchFocus()
        }
        .onAppear {
            if pendingSearchFocus {
                activateSearchFocus()
            }
        }
        .accessibilityIdentifier("project-sidebar-list")
    }

    // MARK: - Search & controls bar

    private var controlsBar: some View {
        HStack(spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textFaint)
                TextField("Search sessions", text: $query)
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.text)
                    .focused(searchFocused)
                    .submitLabel(.search)
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .accessibilityIdentifier("home-search")
                if !query.isEmpty {
                    Button {
                        query = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 13))
                            .foregroundStyle(Theme.textFaint)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Clear search")
                }
            }
            .padding(.horizontal, 9)
            .frame(height: 32)
            .background(Theme.text.opacity(0.055), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .onTapGesture { searchFocused.wrappedValue = true }

            SessionListMenu(showsDevice: true)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 28, height: 28)
                .contentShape(Rectangle())
                .hoverEffect(.highlight)
                .buttonStyle(.plain)

            composeMenu
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 28, height: 28)
                .contentShape(Rectangle())
                .hoverEffect(.highlight)
                .buttonStyle(.plain)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
    }

    private func activateSearchFocus() {
        pendingSearchFocus = false
        searchFocused.wrappedValue = true
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(180))
            if !searchFocused.wrappedValue {
                searchFocused.wrappedValue = true
            }
        }
    }

    // MARK: - Project card

    private func isCardFocused(_ card: ProjectSidebarCard) -> Bool {
        switch selectedRoute {
        case .chat(let chatId):
            return card.contains(chatId: chatId)
        case .space(let spaceId):
            return card.spaceId == spaceId
        default:
            return false
        }
    }

    private func projectCard(
        _ card: ProjectSidebarCard,
        showDevice: Bool,
        showHarness: Bool
    ) -> some View {
        let focused = isCardFocused(card)
        let projectCollapsed = collapsedProjects.contains(card.key)
        let flat = card.inlineGroups
        let hasBody = !projectCollapsed && card.chatCount > 0

        return VStack(alignment: .leading, spacing: 0) {
            projectHeader(
                card,
                focused: focused,
                collapsed: projectCollapsed,
                showDevice: showDevice)

            if hasBody {
                VStack(alignment: .leading, spacing: 1) {
                    if flat {
                        let chats = card.allChats
                        let statusSlot = chats.contains { model.indicator(for: $0) != .idle }
                        ForEach(chats) { chat in
                            sessionRow(
                                chat,
                                statusSlot: statusSlot,
                                showHarness: showHarness,
                                nested: false)
                        }
                    } else {
                        ForEach(card.groups) { group in
                            branchSection(group, showHarness: showHarness)
                        }
                    }
                }
                .padding(.bottom, 6)
            }
        }
        .sidebarCardPlate(isFocused: focused)
    }

    private func projectHeader(
        _ card: ProjectSidebarCard,
        focused: Bool,
        collapsed: Bool,
        showDevice: Bool
    ) -> some View {
        let quiet = card.chatCount == 0
        let summary =
            collapsed
            ? SidebarStatusSummary.of(card.allChats.map { model.indicator(for: $0) })
            : SidebarStatusSummary()

        return HStack(spacing: 5) {
            Button {
                guard !quiet else {
                    if let spaceId = card.spaceId {
                        onOpen(.space(spaceId))
                    }
                    return
                }
                withAnimation(Motion.collapse) {
                    if collapsedProjects.remove(card.key) == nil {
                        collapsedProjects.insert(card.key)
                    }
                }
            } label: {
                HStack(spacing: 6) {
                    projectGlyph(for: card.kind)
                        .frame(width: 15, height: 15)
                    projectHeaderTitleBlock(card, focused: focused, quiet: quiet, showDevice: showDevice)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if card.isOffline {
                        Image(systemName: "icloud.slash")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(Theme.textFaint)
                            .accessibilityLabel("Offline")
                    }
                    if collapsed, !summary.isEmpty {
                        SidebarStatusSummaryView(summary: summary)
                    }
                    if !quiet, collapsed {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(Theme.textFaint)
                    }
                }
                .frame(minHeight: 34)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .hoverEffect(.highlight)

            if let spaceId = card.spaceId {
                Button {
                    onOpen(.newSession(spaceId: spaceId))
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .hoverEffect(.highlight)
                .accessibilityLabel("New Session in \(card.title)")
                .accessibilityIdentifier("sidebar-space-add-\(spaceId)")
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 6)
        .contextMenu {
            if let spaceId = card.spaceId {
                Button("Open Project", systemImage: "folder") {
                    onOpen(.space(spaceId))
                }
                Button("New Session", systemImage: "square.and.pencil") {
                    onOpen(.newSession(spaceId: spaceId))
                }
            }
        }
        .accessibilityIdentifier("sidebar-card-\(card.key)")
    }

    @ViewBuilder
    private func projectHeaderTitleBlock(
        _ card: ProjectSidebarCard,
        focused: Bool,
        quiet: Bool,
        showDevice: Bool
    ) -> some View {
        let hasDevice = showDevice && !card.deviceName.isEmpty
        if let branch = card.inlineBranch {
            // Keep branch icon + label atomic: drop both when the project title
            // and device name already fill the header instead of leaving an
            // orphan branch glyph with a zero-width label.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 6) {
                    Text(card.title)
                        .font(Theme.sans(13, weight: focused ? .semibold : .medium, relativeTo: .footnote))
                        .foregroundStyle(quiet ? Theme.textMuted : Theme.text)
                        .fixedSize(horizontal: true, vertical: false)
                    HStack(spacing: 3) {
                        LineIconView(.gitBranch, size: 10, color: Theme.textFaint)
                        Text(branch)
                            .font(Theme.sans(11, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    Spacer(minLength: 4)
                    if hasDevice {
                        Text(card.deviceName)
                            .font(Theme.sans(10.5, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
                HStack(spacing: 6) {
                    Text(card.title)
                        .font(Theme.sans(13, weight: focused ? .semibold : .medium, relativeTo: .footnote))
                        .foregroundStyle(quiet ? Theme.textMuted : Theme.text)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    if hasDevice {
                        Text(card.deviceName)
                            .font(Theme.sans(10.5, relativeTo: .caption2))
                            .foregroundStyle(Theme.textFaint)
                            .lineLimit(1)
                            .layoutPriority(-1)
                    }
                }
            }
        } else {
            HStack(spacing: 6) {
                Text(card.title)
                    .font(Theme.sans(13, weight: focused ? .semibold : .medium, relativeTo: .footnote))
                    .foregroundStyle(quiet ? Theme.textMuted : Theme.text)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if hasDevice {
                    Text(card.deviceName)
                        .font(Theme.sans(10.5, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .lineLimit(1)
                        .layoutPriority(-1)
                }
            }
        }
    }

    @ViewBuilder
    private func projectGlyph(for kind: ProjectSidebarCardKind) -> some View {
        switch kind {
        case .space:
            LineIconView(.folder, size: 13.5, color: Theme.textMuted)
        case .quickChats:
            LineIconView(.chatRoundLine, size: 13.5, color: Theme.textMuted)
        case .noProject:
            Image(systemName: "tray")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.textMuted)
        }
    }

    // MARK: - Branch / worktree sub-group

    @ViewBuilder
    private func branchSection(_ group: BranchGroup, showHarness: Bool) -> some View {
        let collapsed = collapsedBranches.contains(group.id)
        let summary =
            collapsed
            ? SidebarStatusSummary.of(group.chats.map { model.indicator(for: $0) })
            : SidebarStatusSummary()

        Button {
            withAnimation(Motion.collapse) {
                if collapsedBranches.remove(group.id) == nil {
                    collapsedBranches.insert(group.id)
                }
            }
        } label: {
            HStack(spacing: 6) {
                branchGlyph(group)
                    .frame(width: 12, height: 12)
                Text(group.label)
                    .font(Theme.sans(11, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textMuted.opacity(0.85))
                    .lineLimit(1)
                Spacer(minLength: 4)
                if collapsed, !summary.isEmpty {
                    SidebarStatusSummaryView(summary: summary)
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 8.5, weight: .semibold))
                    .foregroundStyle(Theme.textFaint)
                    .rotationEffect(.degrees(collapsed ? 0 : 90))
            }
            .padding(.horizontal, 10)
            .frame(height: 24)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(group.label), \(group.chats.count) sessions")
        .accessibilityIdentifier("sidebar-branch-\(group.id)")

        if !collapsed {
            let statusSlot = group.chats.contains { model.indicator(for: $0) != .idle }
            VStack(alignment: .leading, spacing: 1) {
                ForEach(group.chats) { chat in
                    sessionRow(
                        chat,
                        statusSlot: statusSlot,
                        showHarness: showHarness,
                        nested: true)
                }
            }
            .padding(.leading, 4)
            .overlay(alignment: .leading) {
                Rectangle()
                    .fill(Theme.border)
                    .frame(width: 1)
                    .padding(.vertical, 3)
            }
            .padding(.leading, 15)
        }
    }

    @ViewBuilder
    private func branchGlyph(_ group: BranchGroup) -> some View {
        if group.isDeviceGroup {
            Image(systemName: "display")
                .font(.system(size: 10, weight: .medium))
                .foregroundStyle(Theme.textFaint)
        } else if group.isWorktree {
            LineIconView(.folderWithFiles, size: 11, color: Theme.textFaint)
        } else {
            LineIconView(.gitBranch, size: 11, color: Theme.textFaint)
        }
    }

    // MARK: - Session row

    private func sessionRow(
        _ chat: Chat,
        statusSlot: Bool,
        showHarness: Bool,
        nested: Bool
    ) -> some View {
        let isSelected = selectedRoute == .chat(chat.id)
        let indicator = model.indicator(for: chat)
        let title = singleLine(chat.displayTitle)
        let badge = model.encryptionBadge(for: chat)

        return Button {
            onOpen(.chat(chat.id))
        } label: {
            HStack(alignment: .center, spacing: 6) {
                if statusSlot {
                    SidebarSessionStatusMark(indicator: indicator)
                        .frame(width: 13, height: 13)
                }
                if let harness = chat.config?.harness, showHarness || harness != "pi" {
                    HarnessBadge(harness: harness, size: 11, neutral: Theme.textMuted)
                }
                Text(title)
                    .font(Theme.sans(12.5, weight: isSelected ? .medium : .regular, relativeTo: .footnote))
                    .foregroundStyle(isSelected ? Theme.text : Theme.text.opacity(0.86))
                    .lineLimit(1)
                if badge != .none {
                    EncryptedMark(badge: badge, size: 9.5)
                        .accessibilityIdentifier("row-\(badge.identifier)-\(chat.id)")
                }
                Spacer(minLength: 4)
                Text(relativeTime(chat.lastMessageAt ?? chat.createdAt))
                    .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.leading, nested ? 8 : 10)
            .padding(.trailing, 8)
            .frame(minHeight: 30)
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .contextMenu {
            OpenInNewWindowItem(chatId: chat.id)
            Button("Rename…", systemImage: "pencil") { actions.rename(chat) }
            Button("Archive", systemImage: "archivebox") {
                withAnimation(Motion.resort) { model.archive(chatId: chat.id) }
            }
            Divider()
            Button("Delete…", systemImage: "trash", role: .destructive) { actions.delete(chat) }
        }
        .accessibilityLabel(rowAccessibilityLabel(title: title, indicator: indicator))
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("sidebar-chat-\(chat.id)")
    }

    private func rowAccessibilityLabel(title: String, indicator: ChatIndicator) -> String {
        switch indicator {
        case .working: return "Working, \(title)"
        case .awaitingInput: return "Needs input, \(title)"
        case .errored: return "Failed, \(title)"
        case .completed: return "Done, \(title)"
        case .idle: return title
        }
    }

    // MARK: - Archived shelf

    private func archivedShelf(_ archived: [Chat]) -> some View {
        let isOpen = archivedOpen || searching
        let visible = Array(archived.prefix(archivedShown))
        let remaining = max(0, archived.count - visible.count)

        return VStack(alignment: .leading, spacing: 2) {
            Rectangle()
                .fill(Theme.border.opacity(0.7))
                .frame(height: 0.5)
                .padding(.horizontal, 8)
                .padding(.vertical, 6)

            Button {
                guard !searching else { return }
                withAnimation(Motion.collapse) {
                    archivedOpen.toggle()
                    archivedShown = Self.archivedInitialCount
                }
            } label: {
                HStack(spacing: 6) {
                    Text("Archived")
                        .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                        .foregroundStyle(Theme.textMuted)
                    Text("\(archived.count)")
                        .font(Theme.sans(11, relativeTo: .caption2))
                        .foregroundStyle(Theme.textFaint)
                        .monospacedDigit()
                    Spacer(minLength: 4)
                    if !searching {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.textFaint)
                            .rotationEffect(.degrees(isOpen ? 90 : 0))
                    }
                }
                .padding(.horizontal, 10)
                .frame(height: 28)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(
                isOpen ? "Collapse archived" : "Expand archived, \(archived.count) sessions"
            )
            .accessibilityIdentifier("sidebar-archived-header")

            if isOpen {
                ForEach(visible, id: \.id) { chat in
                    archivedRow(chat)
                }
                if remaining > 0 {
                    SidebarMoreRow(
                        label: "\(remaining) more",
                        leadingInset: 14,
                        identifier: "sidebar-archived-more"
                    ) {
                        withAnimation(Motion.fadeQuick) {
                            archivedShown = max(archivedShown, Self.archivedInitialCount) + Self.archivedPageSize
                        }
                    }
                } else if archivedShown > Self.archivedInitialCount, archived.count > Self.archivedInitialCount {
                    SidebarMoreRow(
                        label: "Show less",
                        leadingInset: 14,
                        identifier: "sidebar-archived-less"
                    ) {
                        withAnimation(Motion.fadeQuick) {
                            archivedShown = Self.archivedInitialCount
                        }
                    }
                }
            }
        }
    }

    private func archivedRow(_ chat: Chat) -> some View {
        let isSelected = selectedRoute == .chat(chat.id)
        let title = singleLine(chat.displayTitle)

        return Button {
            onOpen(.chat(chat.id))
        } label: {
            HStack(spacing: 6) {
                if let harness = chat.config?.harness, harness != "pi" {
                    HarnessBadge(harness: harness, size: 11, dimmed: true)
                }
                Text(title)
                    .font(Theme.sans(12, relativeTo: .caption))
                    .foregroundStyle(isSelected ? Theme.text : Theme.textMuted)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(relativeTime(chat.lastMessageAt ?? chat.createdAt))
                    .font(Theme.sans(10.5, relativeTo: .caption2))
                    .foregroundStyle(Theme.textFaint)
                    .monospacedDigit()
                    .fixedSize()
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 28)
            .background(
                isSelected ? Theme.text.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .padding(.horizontal, 4)
        .contextMenu {
            OpenInNewWindowItem(chatId: chat.id)
            Button("Rename…", systemImage: "pencil") { actions.rename(chat) }
            Button("Unarchive", systemImage: "tray.and.arrow.up") {
                withAnimation(Motion.resort) { model.unarchive(chatId: chat.id) }
            }
            Divider()
            Button("Delete…", systemImage: "trash", role: .destructive) { actions.delete(chat) }
        }
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("sidebar-archived-\(chat.id)")
    }

    // MARK: - Empty states

    private var emptyProjectsState: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("No Projects")
                .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                .foregroundStyle(Theme.text)
            Text("Connect Cypher on a Mac or Linux device, then add a project folder.")
                .font(Theme.sans(12, relativeTo: .caption))
                .foregroundStyle(Theme.textMuted)
                .fixedSize(horizontal: false, vertical: true)
            Button("Add Project", action: onNewSpace)
                .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
                .buttonStyle(.glass)
                .padding(.top, 4)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .sidebarCardPlate(isFocused: true)
        .padding(10)
        .frame(maxHeight: .infinity, alignment: .top)
    }

    private func filteredOrSearchEmptyState(options: SessionListOptions) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if searching {
                Text("No matching sessions")
                    .font(Theme.sans(13, weight: .medium, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                Text("No results for “\(query)”.")
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
            } else if let mins = options.activeWithinMins {
                Text("No recent sessions")
                    .font(Theme.sans(13, weight: .medium, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                Text("No sessions active in the last \(SessionListOptions.format(mins)).")
                    .font(Theme.sans(11.5, relativeTo: .caption))
                    .foregroundStyle(Theme.textFaint)
                Button("Show all sessions") {
                    withAnimation(Motion.fadeQuick) {
                        var next = listOptions
                        next.activeWithinMins = nil
                        listOptions = next
                    }
                }
                .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                .foregroundStyle(Theme.text)
                .buttonStyle(.plain)
                .padding(.top, 2)
            } else {
                Text("No sessions on this device")
                    .font(Theme.sans(13, weight: .medium, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 16)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

// MARK: - Neutral sidebar status marks

/// Desktop-parity neutral status mark for Sessions sidebar rows (`render.rs`
/// `status_mark`): neutral progress ring while working, amber question mark
/// when awaiting input, green done check when finished unseen, red mark on
/// unseen failure, blank when idle.
private struct SidebarSessionStatusMark: View {
    let indicator: ChatIndicator

    var body: some View {
        switch indicator {
        case .working:
            ProgressRing(state: .running, size: 12)
        case .awaitingInput:
            Image(systemName: "questionmark.circle")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.warning)
        case .completed:
            Image(systemName: "checkmark")
                .font(.system(size: 10.5, weight: .bold))
                .foregroundStyle(Theme.success)
        case .errored:
            Image(systemName: "xmark.circle")
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(Theme.danger)
        case .idle:
            Color.clear.frame(width: 1, height: 1)
        }
    }
}

/// Compact summary of hidden session statuses rendered on collapsed project or
/// branch headers (`group_cards.rs` `render_status_summary`).
private struct SidebarStatusSummaryView: View {
    let summary: SidebarStatusSummary

    var body: some View {
        HStack(spacing: 6) {
            if summary.awaiting > 0 {
                HStack(spacing: 2) {
                    Image(systemName: "questionmark.circle")
                        .font(.system(size: 10.5, weight: .medium))
                    Text("\(summary.awaiting)")
                        .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                        .monospacedDigit()
                }
                .foregroundStyle(Theme.warning)
            }
            if summary.working {
                ProgressRing(state: .running, size: 11)
            }
            if summary.completed > 0 {
                HStack(spacing: 2) {
                    Image(systemName: "checkmark")
                        .font(.system(size: 9.5, weight: .bold))
                    Text("\(summary.completed)")
                        .font(Theme.sans(10.5, weight: .medium, relativeTo: .caption2))
                        .monospacedDigit()
                }
                .foregroundStyle(Theme.success)
            }
        }
    }
}
