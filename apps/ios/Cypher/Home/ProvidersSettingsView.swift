// Settings → Providers on the phone (account menu): the desktop's Providers
// page reduced to what the phone shows today, read only. Antigravity (beta)
// is a row there, as on the desktop (crates/ui/src/settings/providers.rs
// `antigravity_group`), whose detail is AntigravityDetailView. The phone
// never connects or signs a provider in (docs/design/antigravity.md §Q7).

import SwiftUI

struct ProvidersSettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    @State private var deviceId: String?
    @State private var status: AntigravityStatus?
    @State private var loading = false
    @State private var checking = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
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
                Section("Subscriptions") {
                    if let status {
                        NavigationLink {
                            AntigravityDetailView(status: status, checking: checking) {
                                await load(probe: true)
                            }
                        } label: {
                            AntigravityProviderRow(status: status)
                        }
                        .accessibilityIdentifier("providers-antigravity")
                    } else if loading {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text("Checking Antigravity…").foregroundStyle(Theme.textMuted)
                        }
                    } else if let error {
                        Text(error).font(Theme.sans(13)).foregroundStyle(Theme.danger)
                        Button("Retry") { Task { await load(probe: false) } }
                    }
                }
            }
            .navigationTitle("Providers")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { dismiss() }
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

    private func load(probe: Bool) async {
        guard let deviceId else { return }
        if probe { checking = true } else { loading = true }
        error = nil
        defer {
            loading = false
            checking = false
        }
        do {
            status = try await model.antigravityStatus(deviceId: deviceId, probe: probe)
        } catch {
            if !probe { status = nil }
            self.error = "Couldn't reach this device's Antigravity: \(error.localizedDescription)"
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
                HStack(spacing: 4) {
                    Circle().fill(color).frame(width: 5, height: 5)
                    Text(status.rowStatus.label)
                }
                .font(.caption)
                .foregroundStyle(color)
            }
            Text(status.rowDetail).font(.subheadline).foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    /// providers.rs `status_color`.
    private var color: Color {
        switch status.rowStatus.state {
        case "connected": return Theme.success
        case "error": return Theme.danger
        case "signed_out": return Theme.warning
        default: return Theme.textMuted
        }
    }
}
