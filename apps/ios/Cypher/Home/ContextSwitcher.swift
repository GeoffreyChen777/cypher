// Desktop-parity top-left context switcher pill ("Atlas ▾" / "Sessions ▾") for
// the tablet shell sidebar header. Opens a popover listing Sessions (all
// projects & devices), every workspace with its live status mark, and
// "+ New Workspace…".

import SwiftUI

struct ContextSwitcher: View {
    @Environment(AppModel.self) private var model
    let mode: HomeMode
    /// The active workspace when `mode == .workspaces` (nil if none exists yet).
    let activeWorkspace: Bot?
    let onSelectSessions: () -> Void
    let onSelectWorkspace: (Bot) -> Void
    let onNewWorkspace: () -> Void

    @State private var showingMenu = false

    private var needsYouTotal: Int {
        model.data?.needsYouTotal ?? 0
    }

    var body: some View {
        Button {
            showingMenu.toggle()
        } label: {
            triggerLabel
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityLabel(accessibilityLabel)
        .accessibilityValue(mode == .sessions && needsYouTotal > 0 ? WorkspaceChatText.needsYou(needsYouTotal) : "")
        .accessibilityIdentifier("context-switcher")
        .popover(isPresented: $showingMenu, attachmentAnchor: .rect(.bounds), arrowEdge: .top) {
            popoverContent
                .presentationCompactAdaptation(.popover)
        }
    }

    private var triggerLabel: some View {
        HStack(spacing: 7) {
            if mode == .workspaces, let bot = activeWorkspace {
                BotGlyph(bot: bot, size: 18)
                    .accessibilityHidden(true)
                Text(bot.name)
                    .font(Theme.sans(15, weight: .semibold, relativeTo: .headline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                if let botChat = model.chat(id: bot.chatId) {
                    EncryptedHeaderMark(
                        badge: model.headerEncryptionBadge(for: botChat),
                        host: model.deviceName(bot.hostDeviceId))
                }
            } else if mode == .workspaces {
                Image(systemName: HomeMode.workspaces.symbol)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
                Text(HomeMode.workspaces.title)
                    .font(Theme.sans(15, weight: .semibold, relativeTo: .headline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
            } else {
                Image(systemName: HomeMode.sessions.symbol)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
                Text(HomeMode.sessions.title)
                    .font(Theme.sans(15, weight: .semibold, relativeTo: .headline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                if needsYouTotal > 0 {
                    needsCountPill(needsYouTotal)
                }
            }
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(Theme.textFaint)
        }
        .padding(.leading, 4)
        .padding(.trailing, 8)
        .padding(.vertical, 6)
        .frame(minHeight: 34)
        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private var accessibilityLabel: String {
        if mode == .workspaces, let bot = activeWorkspace {
            return "Switch context, \(bot.name)"
        }
        return "Switch context, \(mode.title)"
    }

    private var popoverContent: some View {
        VStack(alignment: .leading, spacing: 2) {
            sessionsRow
            menuDivider
            workspacesList
            menuDivider
            newWorkspaceRow
        }
        .padding(8)
        .frame(minWidth: 252, maxWidth: 292)
        .background(Theme.sheetPanel)
    }

    private var sessionsRow: some View {
        let selected = mode == .sessions
        return Button {
            showingMenu = false
            onSelectSessions()
        } label: {
            HStack(spacing: 10) {
                Image(systemName: HomeMode.sessions.symbol)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
                    .frame(width: 24, height: 24)
                VStack(alignment: .leading, spacing: 1) {
                    Text(HomeMode.sessions.title)
                        .font(Theme.sans(14, weight: .medium, relativeTo: .subheadline))
                        .foregroundStyle(Theme.text)
                    Text("All projects & devices")
                        .font(Theme.sans(11.5, relativeTo: .caption))
                        .foregroundStyle(Theme.textMuted)
                }
                .lineLimit(1)
                Spacer(minLength: 8)
                if selected {
                    checkmark
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .background(
                selected ? Theme.text.opacity(0.07) : Color.clear,
                in: RoundedRectangle(cornerRadius: 9, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("context-switcher-sessions")
    }

    @ViewBuilder
    private var workspacesList: some View {
        if model.bots.isEmpty {
            Text("No workspaces yet")
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textFaint)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        } else if model.bots.count > 6 {
            ScrollView {
                workspaceRowsStack
            }
            .frame(maxHeight: 280)
        } else {
            workspaceRowsStack
        }
    }

    private var workspaceRowsStack: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(model.bots) { bot in
                workspaceRow(bot)
            }
        }
    }

    private func workspaceRow(_ bot: Bot) -> some View {
        let selected = mode == .workspaces && activeWorkspace?.id == bot.id
        return Button {
            showingMenu = false
            onSelectWorkspace(bot)
        } label: {
            HStack(spacing: 10) {
                BotGlyph(bot: bot, size: 18)
                    .frame(width: 24, height: 24)
                    .accessibilityHidden(true)
                Text(bot.name)
                    .font(Theme.sans(14, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer(minLength: 8)
                workspaceStatusMark(for: bot)
                if selected {
                    checkmark
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(
                selected ? Theme.text.opacity(0.07) : Color.clear,
                in: RoundedRectangle(cornerRadius: 9, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("context-switcher-workspace-\(bot.id)")
    }

    @ViewBuilder
    private func workspaceStatusMark(for bot: Bot) -> some View {
        switch model.workspaceRowStatus(bot) {
        case .needsYou(let count):
            needsCountPill(count)
        case .working:
            ProgressRing(state: .running, size: 13)
        case .paused:
            Text("Paused")
                .font(Theme.sans(11.5, relativeTo: .caption))
                .foregroundStyle(Theme.textFaint)
        case .offline:
            Image(systemName: "icloud.slash")
                .font(.system(size: 12))
                .foregroundStyle(Theme.textFaint)
                .accessibilityLabel("Offline")
        case .latest:
            EmptyView()
        }
    }

    private var newWorkspaceRow: some View {
        let disabled = model.devices.isEmpty
        return Button {
            showingMenu = false
            // Let the popover begin dismissing before presenting the settings sheet.
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(150))
                onNewWorkspace()
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: "plus")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(disabled ? Theme.textFaint : Theme.textMuted)
                    .frame(width: 24, height: 24)
                Text("New Workspace…")
                    .font(Theme.sans(14, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(disabled ? Theme.textFaint : Theme.text)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .buttonStyle(.plain)
        .hoverEffect(.highlight)
        .disabled(disabled)
        .accessibilityIdentifier("context-switcher-new-workspace")
    }

    private func needsCountPill(_ count: Int) -> some View {
        Text("\(count)")
            .font(.system(size: 11, weight: .semibold))
            .monospacedDigit()
            .foregroundStyle(Theme.warning)
            .padding(.horizontal, 6)
            .frame(minWidth: 18, minHeight: 18)
            .background(Theme.warning.opacity(0.16), in: Capsule())
    }

    private var checkmark: some View {
        Image(systemName: "checkmark")
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(Theme.text)
    }

    private var menuDivider: some View {
        Rectangle()
            .fill(Theme.border)
            .frame(height: 1)
            .padding(.horizontal, 4)
            .padding(.vertical, 4)
    }
}
