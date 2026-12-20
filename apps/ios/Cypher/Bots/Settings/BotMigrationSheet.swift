// Move an existing workspace in place onto another online desktop host
// (`MigrateBot`): shows the current host's status, lists eligible desktop
// destinations, summarises what moves vs starts fresh, requires explicit
// confirmation for offline takeover, surfaces old-host selected project notes,
// and displays any non-fatal warnings returned by the destination host.

import SwiftUI

struct BotMigrationSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    let bot: Bot
    /// Called as soon as `MigrateBot` commits so the active workspace screen
    /// switches from `previousChatId` to `newChatId`.
    var onMigrated: ((MigrateBotReply) -> Void)?

    @State private var draft: BotMigrationDraft
    @State private var moving = false
    @State private var error: String?
    @State private var completedReply: MigrateBotReply?

    init(bot: Bot, onMigrated: ((MigrateBotReply) -> Void)? = nil) {
        self.bot = bot
        self.onMigrated = onMigrated
        _draft = State(initialValue: BotMigrationDraft(currentHostId: bot.hostDeviceId))
    }

    private var currentHostId: String { draft.currentHostId }
    private var currentHostName: String { model.deviceName(currentHostId) }
    private var currentHostOnline: Bool { model.deviceOnline(currentHostId) }

    private var currentHostLaptop: Bool {
        let platform = model.data?.devices.first { $0.id == currentHostId }?.platform.lowercased() ?? ""
        return ["macos", "darwin"].contains(platform)
    }

    private var migrationHosts: [BotHostOption] {
        BotSettingsDraft.migrationHosts(
            model.data?.devices ?? [], currentHostId: currentHostId, online: model.deviceOnline)
    }

    private var oldHostSelectedProjects: [Space] {
        BotMigrationDraft.oldHostSelectedProjects(
            scope: bot.scope, currentHostId: currentHostId, spaces: model.spaces)
    }

    private var canMigrate: Bool {
        !moving && draft.canMigrate(hosts: migrationHosts, currentHostOnline: currentHostOnline)
    }

    private var selectedTargetName: String {
        guard let targetId = draft.targetDeviceId else { return "the destination device" }
        return migrationHosts.first { $0.id == targetId }?.name ?? model.deviceName(targetId)
    }

    var body: some View {
        NavigationStack {
            Group {
                if let reply = completedReply {
                    completedList(reply)
                } else {
                    migrationForm
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(Theme.surface.ignoresSafeArea())
            .navigationTitle(completedReply == nil ? "Move to Another Device" : "Workspace Moved")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if completedReply == nil {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel") { dismiss() }
                            .disabled(moving)
                            .accessibilityIdentifier("bot-migration-cancel")
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        if moving {
                            ProgressView()
                                .accessibilityIdentifier("bot-migration-progress")
                        } else {
                            Button("Move") { move() }
                                .disabled(!canMigrate)
                                .accessibilityIdentifier("bot-migration-confirm")
                        }
                    }
                } else {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { dismiss() }
                            .accessibilityIdentifier("bot-migration-done")
                    }
                }
            }
            .interactiveDismissDisabled(moving)
        }
        .onAppear { draft.syncTarget(with: migrationHosts) }
        .onChange(of: migrationHosts) { _, hosts in draft.syncTarget(with: hosts) }
    }

    // MARK: Form

    private var migrationForm: some View {
        List {
            if let error {
                errorSection(error)
            }
            currentHostSection
            destinationSection
            if draft.needsOfflineConfirmation(currentHostOnline: currentHostOnline) {
                offlineTakeoverSection
            }
            if !oldHostSelectedProjects.isEmpty {
                oldHostProjectsSection
            }
            summarySection
        }
    }

    private func errorSection(_ message: String) -> some View {
        Section {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "exclamationmark.triangle")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.danger)
                    .padding(.top, 2)
                    .accessibilityHidden(true)
                Text(message)
                    .font(Theme.sans(14, relativeTo: .subheadline))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.vertical, 2)
            .groupedRowStyle()
            .accessibilityIdentifier("bot-migration-error")
        }
    }

    private var currentHostSection: some View {
        Section("Current host") {
            HStack(spacing: 12) {
                Image(systemName: currentHostLaptop ? "laptopcomputer" : "desktopcomputer")
                    .foregroundStyle(Theme.textMuted)
                    .frame(width: 24)
                VStack(alignment: .leading, spacing: 1) {
                    Text(currentHostName)
                        .foregroundStyle(Theme.text)
                    Text(currentHostOnline ? "Online" : "Offline")
                        .font(Theme.sans(13, relativeTo: .footnote))
                        .foregroundStyle(currentHostOnline ? Theme.success : Theme.textMuted)
                }
                Spacer()
            }
            .groupedRowStyle()
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("bot-migration-current-host")
        }
    }

    private var destinationSection: some View {
        Section {
            if migrationHosts.isEmpty {
                Text("No other desktop devices are available.")
                    .foregroundStyle(Theme.textMuted)
                    .groupedRowStyle()
            }
            ForEach(migrationHosts) { host in
                let selected = draft.targetDeviceId == host.id
                Button {
                    draft.targetDeviceId = host.id
                    error = nil
                } label: {
                    HStack(spacing: 12) {
                        Image(systemName: host.laptop ? "laptopcomputer" : "desktopcomputer")
                            .foregroundStyle(Theme.textMuted)
                            .frame(width: 24)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(host.name)
                                .foregroundStyle(host.online ? Theme.text : Theme.textMuted)
                            Text(host.online ? "Online" : "Offline")
                                .font(Theme.sans(13, relativeTo: .footnote))
                                .foregroundStyle(host.online ? Theme.success : Theme.textMuted)
                        }
                        Spacer()
                        if selected {
                            Image(systemName: "checkmark")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(Theme.text)
                        }
                    }
                }
                .disabled(!host.online || moving)
                .groupedRowStyle()
                .accessibilityAddTraits(selected ? .isSelected : [])
                .accessibilityIdentifier("bot-migration-host-\(host.id)")
            }
        } header: {
            Text("Move to")
        } footer: {
            if moving {
                Text("Moving “\(bot.name)” to \(selectedTargetName)…")
            } else if !migrationHosts.contains(where: \.online) {
                Text("Bring another Mac or Linux device online to move this workspace there.")
            } else {
                Text("Choose an online Mac or Linux device.")
            }
        }
    }

    private var offlineTakeoverSection: some View {
        Section {
            Toggle(isOn: $draft.confirmOfflineTakeover) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Move while \(currentHostName) is offline")
                        .foregroundStyle(Theme.text)
                    Text("Unsynced local turns and files on \(currentHostName) will not carry over.")
                        .font(Theme.sans(13, relativeTo: .footnote))
                        .foregroundStyle(Theme.textMuted)
                }
            }
            .disabled(moving)
            .groupedRowStyle()
            .accessibilityIdentifier("bot-migration-offline-confirm")
        } header: {
            Text("Offline takeover")
        } footer: {
            Text(
                "\(currentHostName) is offline. Moving now starts a new topic on the destination without waiting for it to sync."
            )
        }
    }

    private var oldHostProjectsSection: some View {
        let names = oldHostSelectedProjects.map(\.displayName).joined(separator: ", ")
        let detail =
            oldHostSelectedProjects.count == 1
            ? "Selected project “\(names)” lives on \(currentHostName). Work directly won't edit it from the new device; review Projects in Settings after moving."
            : "Selected projects (\(names)) live on \(currentHostName). Work directly won't edit them from the new device; review Projects in Settings after moving."
        return Section {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "info.circle")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.textMuted)
                    .padding(.top, 2)
                    .accessibilityHidden(true)
                Text(detail)
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.vertical, 2)
            .groupedRowStyle()
            .accessibilityIdentifier("bot-migration-old-host-projects")
        }
    }

    private var summarySection: some View {
        Section("What changes") {
            summaryRow(
                symbol: "arrow.right.circle",
                title: "Moves automatically",
                detail: "Memory, topic history, decisions, shortcuts, routines, and external connections.")
            summaryRow(
                symbol: "folder",
                title: "Starts fresh or stays behind",
                detail:
                    "Opens a new topic on the new host. Host-local folder files and permission rules stay on \(currentHostName). Work directly only covers projects hosted on the new device."
            )
        }
    }

    private func summaryRow(symbol: String, title: String, detail: String) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: symbol)
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: 22)
                .padding(.top, 2)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(Theme.sans(15, weight: .medium, relativeTo: .body))
                    .foregroundStyle(Theme.text)
                Text(detail)
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.vertical, 2)
        .groupedRowStyle()
        .accessibilityElement(children: .combine)
    }

    // MARK: Completion with warnings

    private func completedList(_ reply: MigrateBotReply) -> some View {
        let hostName = model.deviceName(reply.bot.hostDeviceId)
        return List {
            Section {
                HStack(alignment: .top, spacing: 12) {
                    Image(systemName: "checkmark.circle")
                        .font(.system(size: 18, weight: .medium))
                        .foregroundStyle(Theme.success)
                        .padding(.top, 1)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Moved to \(hostName)")
                            .font(Theme.sans(16, weight: .medium, relativeTo: .headline))
                            .foregroundStyle(Theme.text)
                        Text("Opened a new topic on \(hostName).")
                            .font(Theme.sans(13, relativeTo: .footnote))
                            .foregroundStyle(Theme.textMuted)
                    }
                }
                .padding(.vertical, 2)
                .groupedRowStyle()
            }
            Section("Notes") {
                ForEach(Array(reply.warnings.enumerated()), id: \.offset) { index, warning in
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: "info.circle")
                            .font(.system(size: 15, weight: .medium))
                            .foregroundStyle(Theme.textMuted)
                            .padding(.top, 2)
                            .accessibilityHidden(true)
                        Text(warning)
                            .font(Theme.sans(14, relativeTo: .subheadline))
                            .foregroundStyle(Theme.text)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.vertical, 2)
                    .groupedRowStyle()
                    .accessibilityIdentifier("bot-migration-warning-\(index)")
                }
            }
        }
    }

    // MARK: Action

    private func move() {
        guard !moving else { return }
        if let problem = draft.problem(hosts: migrationHosts, currentHostOnline: currentHostOnline) {
            error = problem
            return
        }
        guard let targetId = draft.targetDeviceId else { return }
        moving = true
        error = nil
        let forceOffline = draft.forceOffline(currentHostOnline: currentHostOnline)
        Task {
            defer { moving = false }
            do {
                let reply = try await model.workspaceData().migrateBot(
                    botId: bot.id, targetDeviceId: targetId, forceOffline: forceOffline, scope: nil)
                onMigrated?(reply)
                if reply.warnings.isEmpty {
                    dismiss()
                } else {
                    completedReply = reply
                }
            } catch {
                if BotActionError.isOfflineHostError(error) {
                    draft.noteOfflineHostError()
                }
                self.error = (error as? BotActionError)?.message ?? error.localizedDescription
            }
        }
    }
}
