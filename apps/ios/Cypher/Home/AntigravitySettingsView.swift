// Settings → Providers → Antigravity on the phone: a read-only view of a
// device's agy (crates/ui/src/settings/antigravity.rs, the desktop's
// Providers → Antigravity row and its Manage dialog), from the host's
// `GetAntigravityStatus`. The phone never installs, connects or signs agy in
// (docs/design/antigravity.md §Q7): each row says what to do on the computer
// instead.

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
    /// The owner explicitly clicked Disconnect on the desktop: suppresses
    /// auto-connect until they click Connect again.
    var autoConnectDisabled: Bool? = nil

    /// antigravity.rs `should_auto_probe`: whether Providers should follow a
    /// status load with a live probe (detecting and auto-connecting a signed-in
    /// local CLI unless the owner explicitly disconnected).
    var shouldAutoProbe: Bool {
        installed && supported == true && runtimeReady != false && signedIn == nil
            && (enabled || autoConnectDisabled != true)
    }

    /// antigravity.rs `install_line`.
    var installLine: String {
        switch (version, agyPath, installed) {
        case (let version?, let path?, true) where supported == true: return "\(version) · \(path)"
        case (let version?, _, true):
            return "\(version) is older than this Cypher supports (\(minVersion ?? "1.5.25")). Update Antigravity."
        case (nil, let path?, true): return path
        default: return "Not installed. Install it with Homebrew: brew install --cask antigravity-cli"
        }
    }

    /// antigravity.rs `plugin_line` (the state only: the phone offers no action).
    var pluginLine: String { Self.pluginLine(plugin) }

    static func pluginLine(_ plugin: String?) -> String {
        switch plugin {
        case "connected": return "Connected"
        case "stale": return "Out of date"
        default: return "Not connected"
        }
    }

    /// antigravity.rs `connection_line`: the Cypher plugin row, "Not
    /// connected" while Antigravity is off (the desktop's Connect turns it on).
    var connectionLine: String { enabled ? pluginLine : Self.pluginLine("missing") }

    /// antigravity.rs `row_status`: the Providers row's state (its colour key
    /// and label), the first step missing.
    var rowStatus: (state: String, label: String) {
        if !installed { return ("signed_out", "Not installed") }
        if version != nil && supported != true { return ("error", "Update needed") }
        if runtimeReady == false { return ("signed_out", "Needs Runtime update") }
        if !enabled || (plugin ?? "missing") == "missing" { return ("unverified", "Not connected") }
        if plugin == "stale" { return ("signed_out", "Reconnect needed") }
        switch signedIn {
        case true?: return ("connected", "Signed in")
        case false?: return ("signed_out", "Needs sign-in")
        case nil: return ("unverified", "Connected")
        }
    }

    /// antigravity.rs `row_detail`: "Antigravity · <tier>" once signed in.
    var rowDetail: String {
        if signedIn == true, let tier, !tier.isEmpty { return "Antigravity · \(tier)" }
        return "Antigravity app"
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

    /// Antigravity chats can't start on that device because of its permission
    /// control (off, or no sandbox there): the line under it says why and
    /// links to Settings → Permissions (antigravity.rs `control_line`).
    var permissionControlBlocks: Bool {
        HarnessCatalog.antigravityControlNote(permissionControl) != nil
    }

    /// What to run on the computer to sign in (antigravity.rs `shell_line`).
    var signInHint: String? {
        guard signedIn != true else { return nil }
        let line = (signInCommand ?? ["agy"]).map(Self.shellWord).joined(separator: " ")
        return "To sign in, run \(line) on the computer, or use Sign in in its Settings → Providers → Antigravity."
    }

    static func shellWord(_ part: String) -> String {
        let plain = part.unicodeScalars.allSatisfy {
            ($0.isASCII && CharacterSet.alphanumerics.contains($0)) || "/._-+=:@".unicodeScalars.contains($0)
        }
        return plain ? part : "'" + part.replacingOccurrences(of: "'", with: #"'\''"#) + "'"
    }
}

/// Providers → Antigravity: the device's agy, read only (the desktop's
/// Manage dialog without its buttons).
struct AntigravityDetailView: View {
    let status: AntigravityStatus
    let checking: Bool
    /// The device it is about: Open Permissions opens that device's settings.
    var deviceId: String? = nil
    let check: () async -> Void

    @State private var showPermissions = false

    var body: some View {
        Form {
            Section {
                LabeledContent("Status", value: status.rowStatus.label)
                    .accessibilityIdentifier("antigravity-enabled")
                LabeledContent("App") { Text(status.installLine).multilineTextAlignment(.trailing) }
                if status.installed {
                    LabeledContent("Cypher plugin", value: status.connectionLine)
                }
                if status.enabled && status.installed {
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
                        // Chats can't start (control off, or no sandbox there): Settings →
                        // Permissions is where that is turned on or explained, as on the desktop.
                        if status.permissionControlBlocks {
                            Button("Open Permissions") { showPermissions = true }
                                .accessibilityIdentifier("antigravity-open-permissions")
                        }
                    }
                    if status.signedIn == nil {
                        Button("Check sign-in") { Task { await check() } }
                            .disabled(checking)
                    }
                }
            } footer: {
                VStack(alignment: .leading, spacing: 6) {
                    if status.enabled && status.installed, let hint = status.signInHint {
                        Text(hint)
                    }
                    Text(
                        "Antigravity runs on the computer, with its owner's own sign-in. Connect or disconnect it there, in Settings → Providers → Antigravity."
                    )
                    if let error = status.error { Text(error).foregroundStyle(Theme.danger) }
                }
            }
        }
        .navigationTitle("Antigravity")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $showPermissions) { PermissionSettingsView(deviceId: deviceId) }
    }
}
