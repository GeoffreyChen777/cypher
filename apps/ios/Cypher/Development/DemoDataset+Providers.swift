// Settings → Providers and Settings → Permissions in demo mode (`-demo
// -sheet providers`, `-demo -sheet permissions -demo-sandbox
// userns-disabled`): a device with a provider of each kind, Antigravity
// connected while its permission control is off, and a sandbox problem as
// the engine words it (crates/engine/src/pi/sandbox_host.rs, on the shared
// protocol/vectors/sandbox-host-v1.json).

import Foundation

extension DemoDataset {
    func piProviders(deviceId: String) async throws -> [PiProviderRow] {
        try? await Task.sleep(nanoseconds: 150_000_000)
        let checked = Int64(Date().timeIntervalSince1970 * 1000) - 7 * 60_000
        return [
            PiProviderRow(
                id: "local", title: "Local", baseUrl: "http://127.0.0.1:8080/v1", providerType: "newapi",
                credentialSaved: true, state: "connected", modelCount: 4, checkedAt: checked, message: nil),
            PiProviderRow(
                id: "openai-codex", title: "ChatGPT", baseUrl: "", providerType: "oauth", credentialSaved: true,
                state: "connected", modelCount: 12, checkedAt: checked, message: nil),
            PiProviderRow(
                id: "claude-code", title: "Claude", baseUrl: "/opt/homebrew/bin/claude", providerType: "claude-cli",
                credentialSaved: true, state: "connected", modelCount: 3, checkedAt: nil, message: nil),
            PiProviderRow(
                id: "devin", title: "Devin", baseUrl: "", providerType: "oauth", credentialSaved: false,
                state: "signed_out", modelCount: 0, checkedAt: nil, message: nil),
            PiProviderRow(
                id: "mvp-lab", title: nil, baseUrl: "https://api.example.com/v1", providerType: "newapi",
                credentialSaved: true, state: "error", modelCount: 0, checkedAt: checked,
                message: "401 Unauthorized: the key was refused."),
        ]
    }

    func antigravityStatus(deviceId: String, probe: Bool) async throws -> AntigravityStatus {
        try? await Task.sleep(nanoseconds: 150_000_000)
        return AntigravityStatus(
            enabled: true, runtimeReady: true, installed: true, agyPath: "/opt/homebrew/bin/agy",
            version: "1.5.25", minVersion: "1.5.25", supported: true, plugin: "connected", signedIn: true,
            tier: "Google AI Ultra", signInCommand: nil, error: nil, permissionControl: "off")
    }

    /// `-demo-sandbox <reason>`: the problem the engine sends for that
    /// reason on a Linux host (only `userns-disabled` so far: user
    /// namespaces turned off for the whole system).
    func setDemoSandboxProblem(_ reason: String) {
        switch reason {
        case "userns-disabled":
            let file = "/etc/sysctl.d/99-cypher-userns.conf"
            demoSandboxProblem = PermissionSnapshot.SandboxProblem(
                reason: reason,
                why:
                    "This system turns user namespaces off (user.max_user_namespaces=0 or kernel.unprivileged_userns_clone=0), and Landstrip's sandbox needs them. Only an administrator can turn them on, for the whole system.",
                command: nil,
                systemCommand:
                    "printf '%s\\n' 'user.max_user_namespaces=15000' | sudo tee \(file) >/dev/null && sudo sysctl -p \(file)"
            )
        default:
            demoSandboxProblem = nil
        }
    }
}
