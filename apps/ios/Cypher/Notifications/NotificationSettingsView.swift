// Notification settings sheet and the rich two-line in-app banner for
// foreground pushes.

import SwiftUI

struct NotificationSettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    private var controller: NotificationController { model.notifications }
    private func setting<T>(_ keyPath: WritableKeyPath<NotificationPreferences, T>) -> Binding<T> {
        Binding(
            get: { controller.settings[keyPath: keyPath] },
            set: { value in
                var next = controller.settings
                next[keyPath: keyPath] = value
                Task { await controller.updateSettings(next) }
            })
    }
    private func muteToggle(id: String, title: String, subtitle: String) -> some View {
        Toggle(
            isOn: Binding(
                get: { controller.settings.mutedProjects.contains(id) },
                set: { muted in
                    var next = controller.settings
                    next.mutedProjects.removeAll { $0 == id }
                    if muted { next.mutedProjects.append(id) }
                    Task { await controller.updateSettings(next) }
                })
        ) {
            VStack(alignment: .leading) {
                Text(title)
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
        }
    }
    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("iOS permission", value: controller.permission)
                    if controller.permission == "Allowed" {
                        LabeledContent(
                            "App icon badge",
                            value: controller.badgesAllowed
                                ? (controller.badgeCount == 0
                                    ? "No unread sessions" : "\(controller.badgeCount) unread")
                                : "Off in iOS Settings")
                        if !controller.badgesAllowed {
                            Text(
                                "Alerts are allowed but Badges are off, so the unread count can't appear on the app icon. Turn on Badges under Settings › Notifications › Cypher."
                            )
                            .font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                        }
                    }
                    if controller.permission == "Disabled in iOS Settings" {
                        Button("Open iOS Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }
                    } else {
                        Button(
                            controller.registered
                                ? "Update notification permissions" : "Enable notifications on this iPhone"
                        ) {
                            Task { await controller.enable() }
                        }
                        .disabled(!controller.available || controller.busy)
                        Button("Open iOS Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }
                    }
                    if let error = controller.error {
                        Text(error).font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                        Button("Retry") { Task { await controller.refresh(force: true) } }
                    }
                    if model.demo != nil { Text("Notifications are not sent in Demo mode.") }
                }
                Section {
                    Toggle("Approvals & questions", isOn: setting(\.input))
                    Toggle("Failures", isOn: setting(\.failed))
                    Toggle("Completions", isOn: setting(\.completed))
                    Toggle("Standing routine runs", isOn: setting(\.standingRoutines))
                    Toggle("Subagent results", isOn: setting(\.subagents))
                } footer: {
                    Text(
                        "Only the last device used for a session receives its notification, after a 10-second grace window. One-time reminders always notify unless their workspace is muted; standing routine runs and subagent results stay off by default."
                    )
                }
                .disabled(!controller.available || controller.busy)
                Section("Muted projects & workspaces") {
                    if model.spaces.isEmpty && model.bots.isEmpty {
                        Text("No projects or workspaces yet.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(model.spaces) { project in
                            muteToggle(
                                id: project.id,
                                title: project.displayName,
                                subtitle: model.deviceName(project.deviceId))
                        }
                        ForEach(model.bots) { bot in
                            muteToggle(
                                id: bot.id,
                                title: bot.name,
                                subtitle: "Workspace · \(model.deviceName(bot.hostDeviceId))")
                        }
                    }
                }
                .disabled(!controller.available || controller.busy)
                Section {
                    Text(
                        "The app icon badge counts sessions with unread important events in this account. Opening a session clears its count; opening Home does not clear everything. Enable Badges in iOS Settings if the number is hidden."
                    )
                    .font(.footnote).foregroundStyle(.secondary)
                    Text(
                        "Notification preferences apply to this account. Lock-screen alerts show the event type and, for project sessions, the project name — never chat text, titles, workspace names, or commands."
                    )
                    .font(.footnote).foregroundStyle(.secondary)
                }
            }
            .navigationTitle("Notifications")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task { await controller.refresh(force: true) }
        }
    }
}

struct InAppNotificationBanner: View {
    let controller: NotificationController
    var data: (any WorkspaceData)? = nil

    private func iconColor(_ tone: NotificationBannerTone) -> Color {
        switch tone {
        case .warning: return Theme.warning
        case .danger: return Theme.danger
        case .accent: return Theme.accent
        case .success: return Theme.success
        case .neutral: return Theme.textMuted
        }
    }

    var body: some View {
        if let banner = controller.banner {
            let content = NotificationBannerFormatter.format(banner, data: data)
            Button {
                controller.pendingNavigation = banner
                controller.banner = nil
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: content.symbol)
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(iconColor(content.tone))
                        .frame(width: 22)
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 5) {
                            Text(content.title)
                                .font(Theme.sans(13, weight: .semibold))
                                .foregroundStyle(Theme.text)
                                .lineLimit(1)
                                .layoutPriority(1)
                            if let place = content.place, !place.isEmpty {
                                Text("·")
                                    .font(Theme.sans(12, weight: .medium))
                                    .foregroundStyle(Theme.textFaint)
                                Text(place)
                                    .font(Theme.sans(12, weight: .medium))
                                    .foregroundStyle(Theme.textMuted)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                            }
                        }
                        if !content.detail.isEmpty {
                            Text(content.detail)
                                .font(Theme.sans(12))
                                .foregroundStyle(Theme.textMuted)
                                .lineLimit(1)
                                .truncationMode(.tail)
                        }
                    }
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 11)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14))
                .overlay(
                    RoundedRectangle(cornerRadius: 14)
                        .strokeBorder(Theme.border, lineWidth: 0.5)
                )
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
            .padding(.top, 52)
        }
    }
}
