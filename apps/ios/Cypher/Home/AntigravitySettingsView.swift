// Settings → Antigravity on the phone: a read-only view of a device's agy
// (crates/ui/src/settings/antigravity.rs, the desktop's Agents → Antigravity
// block), from the host's `GetAntigravityStatus`. The phone never installs,
// connects or signs agy in (docs/design/antigravity.md §Q7): each row says
// what to do on the computer instead.

import SwiftUI

/// The host's `AgyStatus` (crates/engine/src/rpc/antigravity.rs).
struct AntigravityStatus: Decodable, Equatable, Sendable {
    var enabled = false
    var runtimeReady: Bool? = nil
    var installed = false
    var agyPath: String? = nil
    var version: String? = nil
    var minVersion: String? = nil
    var supported: Bool? = nil
    /// `connected` | `stale` | `missing`.
    var plugin: String? = nil
    /// nil: not probed yet.
    var signedIn: Bool? = nil
    var tier: String? = nil
    var signInCommand: [String]? = nil
    var error: String? = nil
    /// `on` | `off` | `unavailable`; nil from an older host.
    var permissionControl: String? = nil

    /// antigravity.rs `install_line`.
    var installLine: String {
        switch (version, agyPath, installed) {
        case (let version?, let path?, true) where supported == true: return "\(version) · \(path)"
        case (let version?, _, true):
            return "\(version) is older than this Cypher supports (\(minVersion ?? "1.5.25")). Update Antigravity."
        case (nil, let path?, true): return path
        default: return "Not installed. Install it with Homebrew: brew install --cask antigravity"
        }
    }

    /// antigravity.rs `plugin_line` (the state only: the phone offers no action).
    var pluginLine: String {
        switch plugin {
        case "connected": return "Connected"
        case "stale": return "Out of date"
        default: return "Not connected"
        }
    }

    /// antigravity.rs `account_line`.
    var accountLine: String {
        switch signedIn {
        case true?:
            if let tier, !tier.isEmpty { return "Signed in · \(tier)" }
            return "Signed in"
        case false?: return "Signed out"
        case nil: return "Not checked"
        }
    }

    /// antigravity.rs `permission_control_row`: always said when the host
    /// says it, the way Antigravity chats depend on it.
    var permissionControlLine: String? {
        if permissionControl == "on" { return "On · Cypher decides every Antigravity tool call" }
        return HarnessCatalog.antigravityControlNote(permissionControl)
    }

    /// What to run on the computer to sign in (antigravity.rs `shell_line`).
    var signInHint: String? {
        guard signedIn != true else { return nil }
        let line = (signInCommand ?? ["agy"]).map(Self.shellWord).joined(separator: " ")
        return "To sign in, run \(line) on the computer, or use Sign in in its Settings → Agents."
    }

    static func shellWord(_ part: String) -> String {
        let plain = part.unicodeScalars.allSatisfy {
            ($0.isASCII && CharacterSet.alphanumerics.contains($0)) || "/._-+=:@".unicodeScalars.contains($0)
        }
        return plain ? part : "'" + part.replacingOccurrences(of: "'", with: #"'\''"#) + "'"
    }
}

struct AntigravitySettingsView: View {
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
                    .accessibilityIdentifier("antigravity-device")
                } footer: {
                    Text(
                        "Antigravity runs on the computer, with its owner's own sign-in. Change it there, in Settings → Agents."
                    )
                }
                if let status {
                    statusSection(status)
                } else if loading {
                    Section {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text("Checking Antigravity…").foregroundStyle(Theme.textMuted)
                        }
                    }
                }
                if let error {
                    Section {
                        Text(error).font(Theme.sans(13)).foregroundStyle(Theme.danger)
                        Button("Retry") { Task { await load(probe: false) } }
                    }
                }
            }
            .navigationTitle("Antigravity")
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

    private func statusSection(_ status: AntigravityStatus) -> some View {
        Section {
            LabeledContent("Antigravity", value: status.enabled ? "On" : "Off")
                .accessibilityIdentifier("antigravity-enabled")
            LabeledContent("App") { Text(status.installLine).multilineTextAlignment(.trailing) }
            if status.enabled && status.installed {
                LabeledContent("Cypher plugin", value: status.pluginLine)
                LabeledContent("Account") {
                    if checking {
                        ProgressView().controlSize(.small)
                    } else {
                        Text(status.accountLine)
                    }
                }
                .accessibilityIdentifier("antigravity-account")
                if let line = status.permissionControlLine {
                    // A sentence, not a value: under the title, as the desktop's row has it
                    // (squeezed into the value column it wrapped ragged, agy round 7).
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Permission control")
                        Text(line).font(.subheadline).foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityIdentifier("antigravity-permission-control")
                }
                if status.signedIn == nil {
                    Button("Check sign-in") { Task { await load(probe: true) } }
                        .disabled(checking)
                }
            }
        } footer: {
            VStack(alignment: .leading, spacing: 6) {
                if status.enabled && status.installed, let hint = status.signInHint {
                    Text(hint)
                }
                if let error = status.error { Text(error).foregroundStyle(Theme.danger) }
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
