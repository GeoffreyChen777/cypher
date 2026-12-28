// Account › Encryption (docs/design/e2e-chats.md §11): whether this iPhone
// holds the account key, turning encryption on with a recovery passphrase,
// changing and checking it, unlocking with it, the default for new chats
// with what still blocks it, and each device's key state. E2EKeyring does
// the work; demo mode shows a fixed state.

import SwiftUI

struct EncryptionSettingsView: View {
    var embedded = false

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var sheet: RecoveryPassphraseSheet.Mode?
    @State private var actionError: String?

    var body: some View {
        if embedded {
            formBody
        } else {
            NavigationStack {
                formBody
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
                    }
            }
        }
    }

    private var formBody: some View {
        Form {
            if let keyring = model.config?.e2e {
                EncryptionSettingsContent(
                    status: keyring.status, working: keyring.working, deviceName: deviceName,
                    open: { sheet = $0 },
                    setNewChats: { encrypted in
                        Task { @MainActor in
                            do {
                                actionError = nil
                                try await keyring.setNewChatsEncrypted(encrypted)
                            } catch {
                                actionError = error.localizedDescription
                            }
                        }
                    }, actionError: actionError)
            } else if model.demo != nil {
                EncryptionSettingsContent(
                    status: DemoDataset.e2eStatus, working: false, deviceName: deviceName,
                    open: { sheet = $0 }, setNewChats: { _ in }, actionError: nil)
            } else {
                Text("Encryption needs a signed-in account.")
                    .font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
            }
        }
        .navigationTitle("Encryption")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            await model.config?.trust?.sync()
            await model.config?.e2e?.sync()
        }
        .sheet(item: $sheet) { mode in
            RecoveryPassphraseSheet(
                mode: mode, keyring: model.config?.e2e,
                demoOutcome: model.demo != nil ? E2EKeyring.text(.wrongPassphrase) : nil)
        }
    }

    /// A device's name: the chain's, the registry's, or what it is.
    private func deviceName(_ status: E2EDeviceStatus) -> String {
        if let name = status.name { return name }
        if let row = model.data?.devices.first(where: { $0.id == status.deviceId }) { return row.name }
        return status.deviceId.hasPrefix("ios-") ? "an iPhone" : "a device"
    }
}

extension RecoveryPassphraseSheet.Mode: Identifiable {
    var id: String { title }
}

/// The settings themselves, from a status value (so demo mode and tests
/// render them without a key ring).
struct EncryptionSettingsContent: View {
    let status: E2EStatus
    let working: Bool
    let deviceName: (E2EDeviceStatus) -> String
    let open: (RecoveryPassphraseSheet.Mode) -> Void
    let setNewChats: (Bool) -> Void
    let actionError: String?

    var body: some View {
        Section {
            LabeledContent("This iPhone", value: Self.phaseLabel(status))
                .accessibilityIdentifier("e2e-phase")
            if let version = status.keyVersion {
                LabeledContent("Key", value: "Version \(version)")
            }
            if status.publishedVersion > 0 {
                LabeledContent("Recovery passphrase", value: status.recoverySet ? "Set" : "Not set")
            }
        } footer: {
            Text(
                "Encrypted chats are kept on the Cypher server only as ciphertext: Cloudflare and the Cypher server can't read them. The device that runs a chat and the model provider can."
            )
        }
        phaseSection
        if status.phase == .on {
            newChatsSection
            recoverySection
        }
        if !status.devices.isEmpty {
            Section("Devices") {
                ForEach(status.devices) { device in
                    LabeledContent(device.isSelf ? "\(deviceName(device)) (this iPhone)" : deviceName(device)) {
                        Text(Self.deviceLabel(device))
                            .foregroundStyle(device.state == .canRead ? Theme.textMuted : Theme.text)
                    }
                    .accessibilityIdentifier("e2e-device-\(device.deviceId)")
                }
            }
        }
        if let error = actionError ?? status.error {
            Section {
                Text(error).font(Theme.sans(12)).foregroundStyle(Theme.textMuted)
                    .accessibilityIdentifier("e2e-error")
            }
        }
    }

    @ViewBuilder
    private var phaseSection: some View {
        switch status.phase {
        case .unknown:
            Section {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Checking…").foregroundStyle(Theme.textMuted)
                }
            }
        case .unpaired:
            Section {
                Text("Pair this iPhone under Account › Paired devices first.")
                    .font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
            }
        case .notSetUp:
            if status.writePath && status.member {
                Section {
                    actionButton("Turn On Encryption", prominent: true, id: "e2e-turn-on") { open(.setUp) }
                } footer: {
                    Text(
                        "You set a recovery passphrase as you turn it on. It unlocks your encrypted chats on a new device when none of your devices can approve it."
                    )
                }
            } else {
                Section {
                    Text(
                        status.writePath
                            ? "Turn encryption on from a device with full control in your device group."
                            : "Encryption isn't available on this server yet."
                    )
                    .font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
                }
            }
        case .waitingForKey:
            Section {
                Text(EncryptionText.waitingForApproval)
                    .font(Theme.sans(13)).foregroundStyle(Theme.text)
                    .accessibilityIdentifier("e2e-waiting")
                if status.recoverySet {
                    actionButton("Unlock with Recovery Passphrase", prominent: true, id: "e2e-unlock-settings") {
                        open(.unlock)
                    }
                }
            }
        case .on:
            EmptyView()
        }
    }

    private var newChatsSection: some View {
        Section {
            Toggle(
                "Encrypt New Chats",
                isOn: Binding(get: { status.newChatsEncrypted }, set: { setNewChats($0) })
            )
            .disabled(working || !status.member || (!status.writePath && !status.newChatsEncrypted))
            .accessibilityIdentifier("e2e-new-chats")
            if !status.newChatsEncrypted, status.switchValue == "auto" {
                if status.readiness.ready {
                    Text("Every device you use can read encrypted chats.")
                        .font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
                } else {
                    ForEach(status.readiness.blockers, id: \.device) { blocker in
                        Text(blockerLine(blocker))
                            .font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
                    }
                }
            }
        } header: {
            Text("New chats")
        } footer: {
            Text(newChatsFooter)
        }
    }

    private var newChatsFooter: String {
        if !status.writePath { return "New encrypted chats aren't available on this server yet." }
        if status.newChatsEncrypted { return "New chats on devices that can read them are encrypted." }
        if status.switchValue == "auto" {
            return "New chats become encrypted by themselves once every device you use can read them."
        }
        return "Old chats stay as they are."
    }

    private var recoverySection: some View {
        Section {
            if status.recoverySet {
                actionButton("Change Recovery Passphrase", prominent: false, id: "e2e-change") { open(.change) }
                    .disabled(!status.member)
                actionButton("Check Recovery Passphrase", prominent: false, id: "e2e-check") { open(.check) }
            } else {
                actionButton("Set Recovery Passphrase", prominent: true, id: "e2e-set") { open(.change) }
                    .disabled(!status.member)
            }
        } header: {
            Text("Recovery passphrase")
        } footer: {
            Text("Holding the key is enough to change it: the old passphrase isn't needed.")
        }
    }

    private func actionButton(_ title: String, prominent: Bool, id: String, action: @escaping () -> Void)
        -> some View
    {
        NeedsCardButton(title: title, kind: prominent ? .primary : .secondary, busy: working, identifier: id) {
            action()
        }
        .disabled(working)
        .listRowBackground(Color.clear)
        .listRowInsets(EdgeInsets(top: 4, leading: 0, bottom: 4, trailing: 0))
    }

    private func blockerLine(_ blocker: E2EReadiness.Blocker) -> String {
        let device = status.devices.first { $0.deviceId == blocker.device }
        let name =
            device.map(deviceName)
            ?? (blocker.device.hasPrefix("ios-") ? "an iPhone" : "a device")
        let seen = Self.seen(blocker.seenAt)
        switch blocker.reason {
        case "olderCypher": return "\(name) runs an older Cypher (seen \(seen))."
        case "notInGroup": return "\(name) isn't in your device group (seen \(seen))."
        default: return "\(name) hasn't received the key yet (seen \(seen))."
        }
    }

    static func seen(_ at: UInt64) -> String {
        let date = Date(timeIntervalSince1970: TimeInterval(at) / 1000)
        return RelativeDateTimeFormatter().localizedString(for: date, relativeTo: Date())
    }

    static func phaseLabel(_ status: E2EStatus) -> String {
        switch status.phase {
        case .unknown: return "Checking…"
        case .unpaired: return "Not paired"
        case .notSetUp: return "Encryption is off"
        case .waitingForKey: return "Waiting for the key"
        case .on: return "Can read encrypted chats"
        }
    }

    static func deviceLabel(_ device: E2EDeviceStatus) -> String {
        switch device.state {
        case .canRead: return "Can read"
        case .waitingForKey: return "Waiting for the key"
        case .receiveOnly: return "Receive-only"
        case .olderCypher: return "Older Cypher"
        case .notInGroup: return "Not in your group"
        }
    }
}
