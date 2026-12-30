// Grouped Settings sheet mirroring Desktop's 3-group hierarchy:
// Account header, Host (Providers, Permissions), App (Appearance, Notifications),
// Account & Data (Devices, Encryption, Memory), and Sign out.

import SwiftUI

/// Pure grouping and availability model for `SettingsSheet`, mirroring Desktop's
/// 3-group Settings hierarchy (`SettingsSection::NAV_GROUPS`).
enum SettingsMenuGroup: String, CaseIterable, Identifiable {
    case host
    case app
    case accountData

    var id: String { rawValue }

    var title: String {
        switch self {
        case .host: return "Host"
        case .app: return "App"
        case .accountData: return "Account & Data"
        }
    }

    var items: [SettingsMenuItem] {
        switch self {
        case .host: return [.providers, .permissions]
        case .app: return [.appearance, .notifications]
        case .accountData: return [.devices, .encryption, .memory]
        }
    }
}

enum SettingsMenuItem: String, CaseIterable, Identifiable {
    case providers
    case permissions
    case appearance
    case notifications
    case devices
    case encryption
    case memory

    var id: String { rawValue }

    var title: String {
        switch self {
        case .providers: return "Providers"
        case .permissions: return "Permissions"
        case .appearance: return "Appearance"
        case .notifications: return "Notifications"
        case .devices: return "Devices"
        case .encryption: return "Encryption"
        case .memory: return "Memory"
        }
    }

    var symbol: String {
        switch self {
        case .providers: return "key"
        case .permissions: return "checkmark.shield"
        case .appearance: return "circle.lefthalf.filled"
        case .notifications: return "bell"
        case .devices: return "desktopcomputer"
        case .encryption: return "lock"
        case .memory: return "book"
        }
    }
}

/// Pure availability & account header state derived from `AppModel`.
struct SettingsMenuState: Equatable {
    let profile: AccountProfile?
    let isDemo: Bool
    let hasDevices: Bool
    let hasTrust: Bool
    let hasEncryption: Bool

    var accountTitle: String {
        if isDemo {
            return "Demo mode"
        }
        return profile?.name ?? profile?.email ?? "Signed in"
    }

    var accountSubtitle: String? {
        if isDemo {
            return "Local preview workspace"
        }
        guard let profile else { return nil }
        if profile.name != nil, let email = profile.email, !email.isEmpty {
            return email
        }
        return "Synced account"
    }

    func isEnabled(_ item: SettingsMenuItem) -> Bool {
        switch item {
        case .providers, .permissions:
            return hasDevices
        case .appearance, .notifications, .memory:
            return true
        case .devices:
            return hasTrust
        case .encryption:
            return hasEncryption || isDemo
        }
    }
}

struct SettingsSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    private var menuState: SettingsMenuState {
        SettingsMenuState(
            profile: model.profile,
            isDemo: model.demo != nil,
            hasDevices: !model.devices.isEmpty,
            hasTrust: model.config?.trust != nil,
            hasEncryption: model.config?.e2e != nil
        )
    }

    var body: some View {
        let state = menuState
        NavigationStack {
            List {
                accountSection(state)
                hostSection(state)
                appSection
                accountDataSection(state)
                signOutSection
            }
            .listStyle(.insetGrouped)
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    private func accountSection(_ state: SettingsMenuState) -> some View {
        Section {
            HStack(spacing: 12) {
                if let profile = state.profile, !state.isDemo {
                    AccountAvatar(profile: profile, size: 40)
                } else {
                    Image(systemName: state.isDemo ? "sparkles" : "person.crop.circle.fill")
                        .font(.system(size: 32, weight: .regular))
                        .foregroundStyle(Theme.textMuted)
                        .frame(width: 40, height: 40)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(state.accountTitle)
                        .font(Theme.sans(16, weight: .semibold))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    if let subtitle = state.accountSubtitle {
                        Text(subtitle)
                            .font(Theme.sans(13))
                            .foregroundStyle(Theme.textMuted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 4)
            }
            .padding(.vertical, 2)
        }
    }

    private func hostSection(_ state: SettingsMenuState) -> some View {
        Section {
            NavigationLink {
                ProvidersSettingsView(embedded: true)
            } label: {
                Label(SettingsMenuItem.providers.title, systemImage: SettingsMenuItem.providers.symbol)
            }
            .disabled(!state.isEnabled(.providers))
            .accessibilityIdentifier("settings-row-providers")

            NavigationLink {
                PermissionSettingsView(embedded: true)
            } label: {
                Label(SettingsMenuItem.permissions.title, systemImage: SettingsMenuItem.permissions.symbol)
            }
            .disabled(!state.isEnabled(.permissions))
            .accessibilityIdentifier("settings-row-permissions")
        } header: {
            Text(SettingsMenuGroup.host.title)
        } footer: {
            if !state.hasDevices {
                Text("Connect a Mac or Linux host to manage providers and permissions.")
            }
        }
    }

    private var appSection: some View {
        Section(SettingsMenuGroup.app.title) {
            AppearancePicker()
                .accessibilityIdentifier("settings-row-appearance")

            NavigationLink {
                NotificationSettingsView(embedded: true)
            } label: {
                Label(SettingsMenuItem.notifications.title, systemImage: SettingsMenuItem.notifications.symbol)
            }
            .accessibilityIdentifier("settings-row-notifications")
        }
    }

    private func accountDataSection(_ state: SettingsMenuState) -> some View {
        Section(SettingsMenuGroup.accountData.title) {
            NavigationLink {
                PairedDevicesView(embedded: true)
            } label: {
                Label(SettingsMenuItem.devices.title, systemImage: SettingsMenuItem.devices.symbol)
            }
            .disabled(!state.isEnabled(.devices))
            .accessibilityIdentifier("settings-row-devices")

            NavigationLink {
                EncryptionSettingsView(embedded: true)
            } label: {
                Label(SettingsMenuItem.encryption.title, systemImage: SettingsMenuItem.encryption.symbol)
            }
            .disabled(!state.isEnabled(.encryption))
            .accessibilityIdentifier("settings-row-encryption")

            NavigationLink {
                MemorySettingsView(embedded: true)
            } label: {
                Label(SettingsMenuItem.memory.title, systemImage: SettingsMenuItem.memory.symbol)
            }
            .accessibilityIdentifier("settings-row-memory")
        }
    }

    private var signOutSection: some View {
        Section {
            Button(role: .destructive) {
                dismiss()
                model.signOut()
            } label: {
                Text("Sign out")
                    .frame(maxWidth: .infinity, alignment: .center)
            }
            .accessibilityIdentifier("settings-sign-out")
        }
    }
}
