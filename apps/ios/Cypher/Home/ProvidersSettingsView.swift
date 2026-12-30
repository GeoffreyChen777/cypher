// Settings → Providers on the phone (account menu): the desktop's Providers
// page, read only. Every provider the device has is a row, in the desktop's
// order and words (crates/ui/src/settings/providers/model.rs, on the shared
// protocol/vectors/provider-rows-v1.json): Claude Code, the subscription
// sign-ins, Antigravity (beta, whose detail is AntigravityDetailView), then
// the gateways. The phone never connects or signs a provider in
// (docs/design/antigravity.md §Q7): that is done on the computer.

import SwiftUI

struct ProvidersSettingsView: View {
    var embedded = false

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    @State private var deviceId: String?
    @State private var status: AntigravityStatus?
    @State private var providers: [PiProviderRow]?
    @State private var providersError: String?
    @State private var loading = false
    @State private var checking = false
    @State private var error: String?

    var body: some View {
        Group {
            if embedded {
                formBody
            } else {
                NavigationStack {
                    formBody
                        .toolbar {
                            ToolbarItem(placement: .topBarTrailing) {
                                Button("Done") { dismiss() }
                            }
                        }
                }
            }
        }
        .task(id: deviceId) { await load(probe: false) }
        .onAppear {
            if deviceId == nil {
                deviceId = model.devices.first { model.deviceOnline($0.id) }?.id ?? model.devices.first?.id
            }
        }
    }

    private var formBody: some View {
        Form {
            Section {
                Picker("Device", selection: $deviceId) {
                    ForEach(model.devices) { device in
                        Text(model.deviceOnline(device.id) ? device.name : "\(device.name) (offline)")
                            .tag(Optional(device.id))
                    }
                }
                .accessibilityIdentifier("providers-device")
            } footer: {
                Text("Providers are connected on the computer, in its Settings → Providers.")
            }
            let groups = PiProviderRow.groups(providers ?? [])
            Section("Subscriptions") {
                if let claude = groups.claude {
                    PiProviderRowView(row: claude)
                }
                ForEach(groups.signIns) { PiProviderRowView(row: $0) }
                if let status {
                    NavigationLink {
                        AntigravityDetailView(status: status, checking: checking, deviceId: deviceId) {
                            await load(probe: true)
                        }
                    } label: {
                        AntigravityProviderRow(status: status)
                    }
                    .accessibilityIdentifier("providers-antigravity")
                } else if loading {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("Checking providers…").foregroundStyle(Theme.textMuted)
                    }
                } else if let error {
                    Text(error).font(Theme.sans(13)).foregroundStyle(Theme.danger)
                    Button("Retry") { Task { await load(probe: false) } }
                }
            }
            if !groups.gateways.isEmpty {
                Section("API keys") {
                    ForEach(groups.gateways) { PiProviderRowView(row: $0) }
                }
            }
            if let providersError {
                Section {
                    Text(providersError).font(Theme.sans(13)).foregroundStyle(Theme.danger)
                }
            }
        }
        .navigationTitle("Providers")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func load(probe: Bool) async {
        guard let deviceId else { return }
        if probe { checking = true } else { loading = true }
        error = nil
        defer {
            loading = false
            checking = false
        }
        providersError = nil
        // The Pi providers and Antigravity are asked for at once; either can
        // answer without the other.
        async let rows = providerRows(deviceId: deviceId)
        var shouldProbe = false
        do {
            let loaded = try await model.antigravityStatus(deviceId: deviceId, probe: probe)
            status = loaded
            shouldProbe = !probe && loaded.shouldAutoProbe
        } catch {
            if !probe { status = nil }
            self.error = "Couldn't reach this device's Antigravity: \(error.localizedDescription)"
        }
        switch await rows {
        case .success(let rows): providers = rows
        case .failure(let failure):
            if !probe { providers = nil }
            providersError = "Couldn't read this device's providers: \(failure.localizedDescription)"
        }
        if shouldProbe {
            await probeAntigravity(deviceId: deviceId)
        }
    }

    private func probeAntigravity(deviceId: String) async {
        checking = true
        defer { checking = false }
        if let probed = try? await model.antigravityStatus(deviceId: deviceId, probe: true),
            self.deviceId == deviceId
        {
            status = probed
        }
    }

    private func providerRows(deviceId: String) async -> Result<[PiProviderRow], Error> {
        do {
            return .success(try await model.piProviders(deviceId: deviceId))
        } catch {
            return .failure(error)
        }
    }
}

/// One of a device's Pi providers, as `ListPiProviders` sends it
/// (crates/engine/src/pi/providers.rs `PiProviderInfo`), and how its row
/// reads (crates/ui/src/settings/providers/model.rs, on the shared
/// protocol/vectors/provider-rows-v1.json).
struct PiProviderRow: Decodable, Equatable, Identifiable, Sendable {
    var id: String
    var title: String?
    var baseUrl: String
    var providerType: String
    var credentialSaved: Bool?
    var state: String
    var modelCount: Int
    var checkedAt: Int64?
    var message: String?

    var isClaudeCli: Bool { providerType == "claude-cli" }
    var isOAuth: Bool { providerType == "oauth" }

    /// model.rs `status_label`.
    var statusLabel: String {
        switch state {
        case "connected": return isClaudeCli ? "Installed" : "Verified"
        case "error": return "Connection failed"
        case "signed_out":
            if isClaudeCli { return "Needs Claude Code" }
            return isOAuth ? "Needs sign-in" : "Needs API key"
        default: return "Not verified"
        }
    }

    /// model.rs `kind_label`.
    var kindLabel: String {
        if isClaudeCli { return "Claude Code CLI" }
        if id == "devin" { return "Devin account (unofficial)" }
        return isOAuth ? "ChatGPT subscription" : "OpenAI-compatible"
    }

    /// model.rs `provider_title`: its title, else its id.
    var displayTitle: String {
        if let title, !title.isEmpty { return title }
        return id
    }

    /// model.rs `models_label`.
    static func modelsLabel(_ count: Int) -> String { "\(count) \(count == 1 ? "model" : "models")" }

    /// The caption under the title: what it is, then where it points (the
    /// Claude Code CLI) or how many models it lists.
    var caption: String {
        if isClaudeCli { return baseUrl.isEmpty ? kindLabel : "\(kindLabel) · \(baseUrl)" }
        return "\(kindLabel) · \(Self.modelsLabel(modelCount))"
    }

    /// model.rs `MAX_SIGN_INS`.
    static let maxSignIns = 7

    /// model.rs `connection_groups`: the Claude Code CLI row, the sign-ins in
    /// the service's order (at most `maxSignIns`), then the gateways.
    static func groups(_ rows: [PiProviderRow]) -> (
        claude: PiProviderRow?, signIns: [PiProviderRow], gateways: [PiProviderRow]
    ) {
        (
            rows.first(where: \.isClaudeCli), Array(rows.filter(\.isOAuth).prefix(maxSignIns)),
            rows.filter { !$0.isClaudeCli && !$0.isOAuth }
        )
    }
}

/// `ListPiProviders`' reply.
struct PiProvidersReply: Decodable, Sendable {
    var providers: [PiProviderRow]
}

/// A provider's row, read only: its name and state, what it is, where a
/// gateway points, and its problem when it has one (the desktop's
/// `provider_details` without its buttons).
struct PiProviderRowView: View {
    let row: PiProviderRow

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Text(row.displayTitle)
                Spacer(minLength: 8)
                ProviderStateMark(state: row.state, label: row.statusLabel)
            }
            if !row.isClaudeCli && !row.isOAuth {
                Text(row.baseUrl)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Text(row.caption).font(.subheadline).foregroundStyle(.secondary)
            if let message = row.message, !message.isEmpty {
                Text(message).font(.footnote).foregroundStyle(Theme.danger)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("providers-row-\(row.id)")
    }
}

/// A provider's state: a small dot and its label, in the state's colour
/// (providers.rs `status_color`).
struct ProviderStateMark: View {
    let state: String
    let label: String

    var body: some View {
        HStack(spacing: 4) {
            Circle().fill(color).frame(width: 5, height: 5)
            Text(label)
        }
        .font(.caption)
        .foregroundStyle(color)
    }

    private var color: Color {
        switch state {
        case "connected": return Theme.success
        case "error": return Theme.danger
        case "signed_out": return Theme.warning
        default: return Theme.textMuted
        }
    }
}

/// The Antigravity row: its name with a Beta mark, its state and caption
/// (`AntigravityStatus.rowStatus`, `rowDetail`).
struct AntigravityProviderRow: View {
    let status: AntigravityStatus

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Text("Antigravity")
                Text("Beta")
                    .font(.caption2)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .overlay(Capsule().stroke(Theme.textMuted.opacity(0.4)))
                    .foregroundStyle(Theme.textMuted)
                Spacer(minLength: 8)
                ProviderStateMark(state: status.rowStatus.state, label: status.rowStatus.label)
            }
            Text(status.rowDetail).font(.subheadline).foregroundStyle(.secondary)
            // Why its chats can't start here, as the desktop's row says it
            // (rows.rs `antigravity_group`); its detail opens Permissions.
            if status.enabled, status.installed,
                let line = HarnessCatalog.antigravityControlNote(status.permissionControl)
            {
                Label(line, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(Theme.warning)
                    .padding(.top, 2)
                    .accessibilityIdentifier("providers-antigravity-control")
            }
        }
        .accessibilityElement(children: .combine)
    }
}
